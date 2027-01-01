//! The page index of a large file.
//!
//! A page is [`PAGE_BYTES`] of the file at a fixed offset. The index holds the
//! line breaks and the characters of each page as running totals, and one
//! checksum for each page. So a position of the file converts between a byte
//! offset, a character, and a line with one search of the index and one scan of
//! one page. `docs/large-files.md` owns the design.
//!
//! The index reads no file. A worker scans each page with
//! [`PageSummary::scan`] and appends the summaries in file order.

use std::sync::Arc;

use thiserror::Error;

use super::residency::PAGE_BYTES;

/// The page size as a file offset.
pub(super) const PAGE: u64 = PAGE_BYTES as u64;

/// The pages of one shared part of the index.
///
/// A snapshot shares each part, and an append copies the last part at most.
/// This is a buffer size, not a limit: one part covers 256 MiB of the file.
const PART_PAGES: usize = 4096;

// A large file counts its bytes, characters, and lines with 64 bits
// (`docs/large-files.md`), and a text position is a `usize`.
const _: () = assert!(usize::BITS >= u64::BITS);

/// A byte offset of the file of a large buffer.
///
/// It is never a [`ByteOffset`](crate::ByteOffset) of the buffer text: an edit
/// moves the text, and the file keeps its offsets.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileOffset(u64);

impl FileOffset {
    /// Creates a file offset.
    #[must_use]
    pub const fn new(offset: u64) -> Self {
        Self(offset)
    }

    /// Returns the offset in bytes.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The number of one page of a file. Page zero starts at the file offset zero.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PageNumber(u64);

impl PageNumber {
    /// Creates a page number.
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }

    /// Returns the page that holds one file offset.
    #[must_use]
    pub const fn of(offset: FileOffset) -> Self {
        Self(offset.0 / PAGE)
    }

    /// Returns the number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the file offset of the first byte of the page.
    #[must_use]
    pub const fn start(self) -> FileOffset {
        FileOffset(self.0 * PAGE)
    }
}

/// Reports whether a byte continues a UTF-8 character.
pub(super) const fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// The high bit of each byte of a word.
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;

/// Counts the continuation bytes of one word of eight bytes.
const fn continuations_of(word: u64) -> u32 {
    // A continuation byte has its bit 7 set and its bit 6 clear.
    (word & (!word << 1) & HIGH_BITS).count_ones()
}

/// Counts the line feeds of one word of eight bytes.
const fn breaks_of(word: u64) -> u32 {
    const LINE_FEEDS: u64 = 0x0A0A_0A0A_0A0A_0A0A;
    const LOW_BITS: u64 = !HIGH_BITS;
    // A line feed is a zero byte of the difference. The sum sets bit 7 of each
    // other byte, and it never carries into the next byte.
    let other = word ^ LINE_FEEDS;
    let not_zero = ((other & LOW_BITS) + LOW_BITS) | other;
    8 - (not_zero & HIGH_BITS).count_ones()
}

/// Splits bytes into words of eight bytes and the rest.
fn words(bytes: &[u8]) -> (impl Iterator<Item = u64> + '_, &[u8]) {
    let (words, rest) = bytes.as_chunks::<8>();
    (words.iter().map(|word| u64::from_le_bytes(*word)), rest)
}

/// Counts the characters that start in `bytes`.
pub(super) fn count_chars(bytes: &[u8]) -> u64 {
    let (words, rest) = words(bytes);
    let continuations: u64 = words.map(|word| u64::from(continuations_of(word))).sum();
    let rest_chars = rest.iter().filter(|byte| !is_continuation(**byte)).count();
    (bytes.len() - rest.len()) as u64 - continuations + rest_chars as u64
}

/// Counts the line breaks in `bytes`.
pub(super) fn count_breaks(bytes: &[u8]) -> u64 {
    let (words, rest) = words(bytes);
    let breaks: u64 = words.map(|word| u64::from(breaks_of(word))).sum();
    breaks + rest.iter().filter(|byte| **byte == b'\n').count() as u64
}

/// Returns the offset of the byte number `nth`, counted from zero, among the
/// bytes that `counts` names. `count_of` counts those bytes in one word.
fn nth_offset(
    bytes: &[u8],
    mut nth: u64,
    count_of: impl Fn(u64) -> u32,
    counts: impl Fn(u8) -> bool,
) -> Option<usize> {
    let (words, _) = words(bytes);
    let mut offset = 0;
    for word in words {
        let count = u64::from(count_of(word));
        if count > nth {
            break;
        }
        nth -= count;
        offset += 8;
    }
    bytes[offset..]
        .iter()
        .enumerate()
        .filter(|(_, byte)| counts(**byte))
        .nth(nth as usize)
        .map(|(at, _)| offset + at)
}

/// Returns the offset at which the character number `nth` of `bytes` starts,
/// counted from zero.
pub(super) fn char_offset(bytes: &[u8], nth: u64) -> Option<usize> {
    nth_offset(
        bytes,
        nth,
        |word| 8 - continuations_of(word),
        |byte| !is_continuation(byte),
    )
}

/// Returns the offset behind the line feed number `nth` of `bytes`, counted
/// from one.
pub(super) fn offset_after_break(bytes: &[u8], nth: u64) -> Option<usize> {
    nth_offset(bytes, nth.checked_sub(1)?, breaks_of, |byte| byte == b'\n').map(|at| at + 1)
}

/// What the index pass found in one page.
///
/// A character belongs to the page that holds its first byte. A `\r\n` pair is
/// one line break, and it belongs to the page of its `\n`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageSummary {
    len: u32,
    line_breaks: u32,
    chars: u32,
    partial_tail: u8,
    ends_with_line_break: bool,
    checksum: u64,
}

impl PageSummary {
    /// Scans the bytes of one page of valid UTF-8 text.
    ///
    /// The page can start inside a character and can end inside one. The
    /// caller supplies the checksum, because this crate chooses no hash.
    ///
    /// # Panics
    ///
    /// Panics when `bytes` is longer than [`PAGE_BYTES`].
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::PageSummary;
    ///
    /// let summary = PageSummary::scan("one\r\ntw\u{f6}\n".as_bytes(), 7);
    /// assert_eq!(summary.line_breaks(), 2);
    /// assert_eq!(summary.chars(), 9);
    /// assert_eq!(summary.len_bytes(), 10);
    /// ```
    #[must_use]
    pub fn scan(bytes: &[u8], checksum: u64) -> Self {
        assert!(bytes.len() <= PAGE_BYTES, "a page holds PAGE_BYTES at most");
        // The last character is partial when its first byte announces more
        // bytes than the page still holds.
        let partial_tail = bytes
            .iter()
            .rev()
            .take(4)
            .position(|byte| !is_continuation(*byte))
            .map_or(0, |back| {
                let lead = bytes[bytes.len() - 1 - back];
                let width = match lead {
                    0xC0..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xFF => 4,
                    _ => 1,
                };
                if width > back + 1 { back + 1 } else { 0 }
            });
        Self {
            len: bytes.len() as u32,
            line_breaks: count_breaks(bytes) as u32,
            chars: count_chars(bytes) as u32,
            partial_tail: partial_tail as u8,
            ends_with_line_break: bytes.last() == Some(&b'\n'),
            checksum,
        }
    }

    /// Returns the length of the page, in bytes.
    #[must_use]
    pub const fn len_bytes(&self) -> usize {
        self.len as usize
    }

    /// Returns the line breaks of the page.
    #[must_use]
    pub const fn line_breaks(&self) -> usize {
        self.line_breaks as usize
    }

    /// Returns the characters that start in the page.
    #[must_use]
    pub const fn chars(&self) -> usize {
        self.chars as usize
    }

    /// Returns the checksum that the caller supplied.
    #[must_use]
    pub const fn checksum(&self) -> u64 {
        self.checksum
    }
}

/// The running totals at the end of one page, and the checksum of the page.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PageTotals {
    /// The line breaks from the file start to the end of the page.
    pub line_breaks: u64,
    /// The characters that start between the file start and the end of the page.
    pub chars: u64,
    /// The checksum of the bytes of the page.
    pub checksum: u64,
}

/// A rejected change of a page index.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum PageIndexError {
    /// The first page of the batch is not the last page or the page after it.
    #[error("the batch starts at page {first}; the index holds {pages} pages")]
    NotAtTheEnd {
        /// The first page of the rejected batch.
        first: u64,
        /// The pages that the index holds.
        pages: u64,
    },
    /// A page in front of the last page is shorter than one page.
    #[error("page {page} is short and is not the last page")]
    ShortPage {
        /// The short page.
        page: u64,
    },
    /// A page that replaces the last page is shorter than that page.
    #[error("page {page} would shrink")]
    Shrinks {
        /// The page.
        page: u64,
    },
    /// The totals of a stored index do not ascend or do not fit the length.
    #[error("the stored totals are not the totals of one file")]
    Inconsistent,
}

/// The index of the pages of one large file that the load has reached.
///
/// A clone shares the storage, so a snapshot of a buffer costs no copy of the
/// index.
///
/// # Examples
///
/// ```
/// use kvim_core::{PageIndex, PageNumber, PageSummary};
///
/// let mut index = PageIndex::new();
/// index
///     .extend(PageNumber::new(0), [PageSummary::scan(b"one\ntwo\n", 0)])
///     .expect("the batch starts at the end of the index");
/// assert_eq!(index.page_count(), 1);
/// assert_eq!(index.len_bytes().get(), 8);
/// assert_eq!(index.line_breaks(), 2);
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageIndex {
    parts: Vec<Arc<Vec<PageTotals>>>,
    pages: u64,
    bytes: u64,
    /// The bytes of a character at the end that the next page completes.
    partial_tail: u8,
    ends_with_line_break: bool,
}

impl PageIndex {
    /// Creates the index of no page.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds an index from the totals of each page and the file length.
    ///
    /// The stored page index uses it. `ends_with_line_break` reports whether
    /// the last byte of the file is a line feed.
    ///
    /// # Errors
    ///
    /// Returns [`PageIndexError::Inconsistent`] when the totals descend, when a
    /// page holds more characters or line breaks than bytes, or when the page
    /// count does not fit `len_bytes`.
    pub fn from_totals(
        totals: Vec<PageTotals>,
        len_bytes: FileOffset,
        ends_with_line_break: bool,
    ) -> Result<Self, PageIndexError> {
        let bytes = len_bytes.get();
        if bytes.div_ceil(PAGE) != totals.len() as u64 {
            return Err(PageIndexError::Inconsistent);
        }
        let mut before = PageTotals::default();
        for (page, entry) in totals.iter().enumerate() {
            let len = (bytes - page as u64 * PAGE).min(PAGE);
            let fits = |now: u64, earlier: u64| now >= earlier && now - earlier <= len;
            if !fits(entry.chars, before.chars) || !fits(entry.line_breaks, before.line_breaks) {
                return Err(PageIndexError::Inconsistent);
            }
            before = *entry;
        }
        if ends_with_line_break && before.line_breaks == 0 {
            return Err(PageIndexError::Inconsistent);
        }
        Ok(Self {
            pages: totals.len() as u64,
            parts: totals
                .chunks(PART_PAGES)
                .map(|part| Arc::new(part.to_vec()))
                .collect(),
            bytes,
            partial_tail: 0,
            ends_with_line_break,
        })
    }

    /// Appends pages in file order.
    ///
    /// `first` is the page after the last page. While the last page is short,
    /// `first` is that page, and the first summary replaces it: a file that
    /// grows fills its last page first.
    ///
    /// # Errors
    ///
    /// Returns a [`PageIndexError`] when the batch does not continue the index.
    /// The index is then unchanged.
    pub fn extend(
        &mut self,
        first: PageNumber,
        summaries: impl IntoIterator<Item = PageSummary>,
    ) -> Result<(), PageIndexError> {
        let mut staged = self.clone();
        let last_is_short = !staged.bytes.is_multiple_of(PAGE);
        if last_is_short && first.get() + 1 == staged.pages {
            let old_len = staged.bytes - first.start().get();
            let mut summaries = summaries.into_iter();
            let Some(summary) = summaries.next() else {
                return Ok(());
            };
            if u64::from(summary.len) < old_len {
                return Err(PageIndexError::Shrinks { page: first.get() });
            }
            staged.pop();
            staged.push(summary)?;
            for summary in summaries {
                staged.push(summary)?;
            }
        } else if first.get() == staged.pages {
            for summary in summaries {
                staged.push(summary)?;
            }
        } else {
            return Err(PageIndexError::NotAtTheEnd {
                first: first.get(),
                pages: staged.pages,
            });
        }
        *self = staged;
        Ok(())
    }

    fn pop(&mut self) {
        let part = self.parts.last_mut().expect("the index holds a page");
        Arc::make_mut(part).pop();
        if part.is_empty() {
            self.parts.pop();
        }
        self.pages -= 1;
        self.bytes = self.pages * PAGE;
    }

    fn push(&mut self, summary: PageSummary) -> Result<(), PageIndexError> {
        if !self.bytes.is_multiple_of(PAGE) {
            return Err(PageIndexError::ShortPage {
                page: self.pages - 1,
            });
        }
        if summary.len == 0 {
            return Ok(());
        }
        let before = self.totals_before(self.pages);
        let entry = PageTotals {
            line_breaks: before.line_breaks + u64::from(summary.line_breaks),
            chars: before.chars + u64::from(summary.chars),
            checksum: summary.checksum,
        };
        match self.parts.last_mut() {
            Some(part) if part.len() < PART_PAGES => Arc::make_mut(part).push(entry),
            _ => self.parts.push(Arc::new(vec![entry])),
        }
        self.pages += 1;
        self.bytes += u64::from(summary.len);
        self.partial_tail = summary.partial_tail;
        self.ends_with_line_break = summary.ends_with_line_break;
        Ok(())
    }

    /// Returns the number of pages.
    #[must_use]
    pub const fn page_count(&self) -> u64 {
        self.pages
    }

    /// Returns the bytes of the file that the index covers.
    #[must_use]
    pub const fn len_bytes(&self) -> FileOffset {
        FileOffset(self.bytes)
    }

    /// Returns the end of the text: the covered bytes without a character that
    /// the next page completes.
    #[must_use]
    pub const fn text_end(&self) -> FileOffset {
        FileOffset(self.bytes - self.partial_tail as u64)
    }

    /// Returns the complete characters of the covered bytes.
    #[must_use]
    pub fn chars(&self) -> u64 {
        self.totals_before(self.pages).chars - u64::from(self.partial_tail > 0)
    }

    /// Returns the line breaks of the covered bytes.
    #[must_use]
    pub fn line_breaks(&self) -> u64 {
        self.totals_before(self.pages).line_breaks
    }

    /// Reports whether the last covered byte is a line feed.
    #[must_use]
    pub const fn ends_with_line_break(&self) -> bool {
        self.ends_with_line_break
    }

    /// Returns the summary of one full page that a later page follows.
    ///
    /// A save copies such a page of the old file without a read, and the
    /// index of the new file takes this summary. The summary does not record
    /// how the page ends, so the caller scans the last page of a file itself.
    /// Returns `None` for the last page and for a page outside the index.
    #[must_use]
    pub fn inner_summary(&self, page: PageNumber) -> Option<PageSummary> {
        let number = page.get();
        if number + 1 >= self.pages {
            return None;
        }
        let (before, entry) = (self.totals_before(number), self.entry(number));
        Some(PageSummary {
            len: PAGE as u32,
            line_breaks: (entry.line_breaks - before.line_breaks) as u32,
            chars: (entry.chars - before.chars) as u32,
            partial_tail: 0,
            ends_with_line_break: false,
            checksum: entry.checksum,
        })
    }

    /// Returns the running totals and the checksum of one page.
    #[must_use]
    pub fn totals(&self, page: PageNumber) -> Option<PageTotals> {
        (page.get() < self.pages).then(|| self.entry(page.get()))
    }

    /// Returns the totals of each page in file order.
    pub fn iter(&self) -> impl Iterator<Item = PageTotals> + '_ {
        self.parts.iter().flat_map(|part| part.iter().copied())
    }

    /// Returns the bytes of one page, or zero for a page that the index lacks.
    #[must_use]
    pub fn page_len(&self, page: PageNumber) -> usize {
        self.bytes.saturating_sub(page.start().get()).min(PAGE) as usize
    }

    fn entry(&self, page: u64) -> PageTotals {
        let page = page as usize;
        self.parts[page / PART_PAGES][page % PART_PAGES]
    }

    /// Returns the totals of the pages in front of `page`.
    pub(super) fn totals_before(&self, page: u64) -> PageTotals {
        match page.checked_sub(1) {
            Some(last) => self.entry(last),
            None => PageTotals::default(),
        }
    }

    /// Returns the first page whose running total passes `target`.
    fn search(&self, passes: impl Fn(&PageTotals) -> bool) -> u64 {
        let (mut low, mut high) = (0, self.pages);
        while low < high {
            let middle = low + (high - low) / 2;
            if passes(&self.entry(middle)) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        debug_assert!(low < self.pages, "the caller names a position of the index");
        low
    }

    /// Returns the page in which the character `char_number` of the file starts.
    pub(super) fn page_of_char(&self, char_number: u64) -> u64 {
        self.search(|entry| entry.chars > char_number)
    }

    /// Returns the page that holds the line break `break_number`, counted from one.
    pub(super) fn page_of_break(&self, break_number: u64) -> u64 {
        self.search(|entry| entry.line_breaks >= break_number)
    }
}

#[cfg(test)]
#[path = "page_index_tests.rs"]
mod tests;
