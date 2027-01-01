//! One piece of the text of a large buffer, and the source of page text.
//!
//! A piece names a run of text: a byte range of the file, or a range of a text
//! that the user added. A piece of the file takes its sums from the page
//! index. A position inside a piece costs one scan of one page at most.

use std::fmt;
use std::ops::{Add, Range, Sub};
use std::sync::Arc;

use super::page_index::{
    PAGE, PageIndex, PageNumber, char_offset, count_breaks, count_chars, is_continuation,
    offset_after_break,
};
use super::page_lines::{LineTable, LineTables};
use super::residency::{NotResident, PAGE_BYTES, TextRead};

/// The reader of the pages of one large file.
///
/// The owner of a buffer supplies it, because `kvim-core` does no input and no
/// output. The source of the event loop returns [`NotResident`] for a page that
/// it does not hold. The source of a worker reads the file and waits.
///
/// A source that cannot read a page, or that finds other bytes than the index
/// recorded, also returns [`NotResident`] and keeps the typed cause for its
/// owner.
pub trait PageSource: fmt::Debug + Send + Sync {
    /// Returns the bytes of one page, as the page index recorded them.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the source does not hold the page.
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>>;
}

/// The size of a run of text in each of its three measures.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Sums {
    pub(super) bytes: u64,
    pub(super) chars: u64,
    pub(super) breaks: u64,
}

impl Sums {
    pub(super) fn of(text: &[u8]) -> Self {
        Self {
            bytes: text.len() as u64,
            chars: count_chars(text),
            breaks: count_breaks(text),
        }
    }
}

impl Add for Sums {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            chars: self.chars + other.chars,
            breaks: self.breaks + other.breaks,
        }
    }
}

impl Sub for Sums {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self {
            bytes: self.bytes - other.bytes,
            chars: self.chars - other.chars,
            breaks: self.breaks - other.breaks,
        }
    }
}

/// The page index and the page source of one read.
#[derive(Clone, Copy)]
pub(super) struct Pages<'a> {
    pub(super) index: &'a PageIndex,
    pub(super) source: &'a dyn PageSource,
    pub(super) lines: &'a LineTables,
}

impl Pages<'_> {
    /// Returns the bytes of one page with the length that the index recorded.
    fn page(&self, page: u64) -> TextRead<PageBytes> {
        let number = PageNumber::new(page);
        let len = self.index.page_len(number);
        let bytes = self.source.page(number)?;
        // A shorter page is a page of another file state.
        if bytes.len() < len {
            return Err(NotResident);
        }
        Ok(PageBytes { bytes, len })
    }

    /// Returns the bytes of one page and its line table.
    fn page_lines(&self, page: u64) -> TextRead<(PageBytes, Arc<LineTable>)> {
        let bytes = self.page(page)?;
        let table = self.lines.table(page, &bytes.bytes, bytes.len);
        Ok((bytes, table))
    }
}

struct PageBytes {
    bytes: Arc<[u8]>,
    len: usize,
}

impl PageBytes {
    fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// One run of text.
#[derive(Clone, Debug)]
pub(super) enum Piece {
    /// A byte range of the file. It starts and ends between two characters.
    File {
        /// The file offset of the first byte.
        start: u64,
        /// The sums of the range.
        sums: Sums,
        /// The characters that start in the file in front of `start`.
        chars_before: u64,
        /// The line breaks of the file in front of `start`.
        breaks_before: u64,
    },
    /// A range of one text that the user added. It holds one page at most.
    Added {
        /// The complete added text, which its pieces share.
        text: Arc<str>,
        /// The offset of the first byte in `text`.
        start: usize,
        /// The sums of the range.
        sums: Sums,
    },
}

impl Piece {
    /// Returns the pieces of one added text, each of one page at most.
    pub(super) fn added(text: &str) -> Vec<Self> {
        let text: Arc<str> = Arc::from(text);
        let mut pieces = Vec::with_capacity(text.len() / PAGE_BYTES + 1);
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + PAGE_BYTES).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            pieces.push(Self::Added {
                text: Arc::clone(&text),
                start,
                sums: Sums::of(&text.as_bytes()[start..end]),
            });
            start = end;
        }
        pieces
    }

    pub(super) const fn sums(&self) -> Sums {
        match self {
            Self::File { sums, .. } | Self::Added { sums, .. } => *sums,
        }
    }

    fn added_bytes(text: &str, start: usize, sums: Sums) -> &[u8] {
        &text.as_bytes()[start..start + sums.bytes as usize]
    }

    /// Returns the sums of the first `chars` characters of the piece.
    pub(super) fn prefix_at_char(&self, pages: Pages<'_>, chars: u64) -> TextRead<Sums> {
        let whole = self.sums();
        if chars == 0 {
            return Ok(Sums::default());
        }
        if chars >= whole.chars {
            return Ok(whole);
        }
        match self {
            Self::File {
                chars_before,
                breaks_before,
                start,
                ..
            } => {
                let number = chars_before + chars;
                let page = pages.index.page_of_char(number);
                let before = pages.index.totals_before(page);
                let (bytes, table) = pages.page_lines(page)?;
                let at = table
                    .at_char(bytes.get(), number - before.chars)
                    .ok_or(NotResident)?;
                Ok(Sums {
                    bytes: page * PAGE + at.at as u64 - start,
                    chars,
                    breaks: before.line_breaks + at.breaks - breaks_before,
                })
            }
            Self::Added { text, start, sums } => {
                let bytes = Self::added_bytes(text, *start, *sums);
                let at = char_offset(bytes, chars).unwrap_or(bytes.len());
                Ok(Sums {
                    bytes: at as u64,
                    chars,
                    breaks: count_breaks(&bytes[..at]),
                })
            }
        }
    }

    /// Returns the sums of the first `bytes` bytes of the piece, or `None`
    /// when that offset lies inside a character.
    pub(super) fn prefix_at_byte(&self, pages: Pages<'_>, bytes: u64) -> TextRead<Option<Sums>> {
        let whole = self.sums();
        if bytes == 0 {
            return Ok(Some(Sums::default()));
        }
        if bytes >= whole.bytes {
            return Ok(Some(whole));
        }
        match self {
            Self::File {
                chars_before,
                breaks_before,
                start,
                ..
            } => {
                let offset = start + bytes;
                let page = offset / PAGE;
                let at = (offset % PAGE) as usize;
                let before = pages.index.totals_before(page);
                let (text, table) = pages.page_lines(page)?;
                let text = text.get();
                if text.get(at).is_none_or(|byte| is_continuation(*byte)) {
                    return Ok(None);
                }
                let at = table.at_byte(text, at);
                Ok(Some(Sums {
                    bytes,
                    chars: before.chars + at.chars - chars_before,
                    breaks: before.line_breaks + at.breaks - breaks_before,
                }))
            }
            Self::Added { text, start, sums } => {
                let text = Self::added_bytes(text, *start, *sums);
                let at = bytes as usize;
                if is_continuation(text[at]) {
                    return Ok(None);
                }
                Ok(Some(Sums::of(&text[..at])))
            }
        }
    }

    /// Returns the sums of the piece up to the end of its line break `number`,
    /// counted from one.
    pub(super) fn prefix_at_break(&self, pages: Pages<'_>, number: u64) -> TextRead<Sums> {
        debug_assert!(number >= 1 && number <= self.sums().breaks);
        let after_break =
            |bytes: &[u8], nth: u64| offset_after_break(bytes, nth).ok_or(NotResident);
        match self {
            Self::File {
                chars_before,
                breaks_before,
                start,
                ..
            } => {
                let number_in_file = breaks_before + number;
                let page = pages.index.page_of_break(number_in_file);
                let before = pages.index.totals_before(page);
                let (_, table) = pages.page_lines(page)?;
                let at = table
                    .after_break(number_in_file - before.line_breaks)
                    .ok_or(NotResident)?;
                Ok(Sums {
                    bytes: page * PAGE + at.at as u64 - start,
                    chars: before.chars + at.chars - chars_before,
                    breaks: number,
                })
            }
            Self::Added { text, start, sums } => {
                let bytes = Self::added_bytes(text, *start, *sums);
                let at = after_break(bytes, number)?;
                Ok(Sums::of(&bytes[..at]))
            }
        }
    }

    /// Splits the piece behind a prefix that one of the prefix reads returned.
    pub(super) fn split(&self, prefix: Sums) -> (Self, Self) {
        let rest = self.sums() - prefix;
        match self {
            Self::File {
                start,
                chars_before,
                breaks_before,
                ..
            } => (
                Self::File {
                    start: *start,
                    sums: prefix,
                    chars_before: *chars_before,
                    breaks_before: *breaks_before,
                },
                Self::File {
                    start: start + prefix.bytes,
                    sums: rest,
                    chars_before: chars_before + prefix.chars,
                    breaks_before: breaks_before + prefix.breaks,
                },
            ),
            Self::Added { text, start, .. } => (
                Self::Added {
                    text: Arc::clone(text),
                    start: *start,
                    sums: prefix,
                },
                Self::Added {
                    text: Arc::clone(text),
                    start: start + prefix.bytes as usize,
                    sums: rest,
                },
            ),
        }
    }

    /// Appends the bytes of one byte range of the piece to `out`.
    pub(super) fn read(
        &self,
        pages: Pages<'_>,
        range: Range<u64>,
        out: &mut Vec<u8>,
    ) -> TextRead<()> {
        debug_assert!(range.start <= range.end && range.end <= self.sums().bytes);
        match self {
            Self::File { start, .. } => {
                let mut offset = start + range.start;
                let end = start + range.end;
                while offset < end {
                    let page = offset / PAGE;
                    let bytes = pages.page(page)?;
                    let from = (offset % PAGE) as usize;
                    let to = (end - page * PAGE).min(PAGE) as usize;
                    out.extend_from_slice(bytes.get().get(from..to).ok_or(NotResident)?);
                    offset = page * PAGE + to as u64;
                }
            }
            Self::Added { text, start, .. } => {
                let from = start + range.start as usize;
                let to = start + range.end as usize;
                out.extend_from_slice(&text.as_bytes()[from..to]);
            }
        }
        Ok(())
    }
}
