//! The index pass of a large file.
//!
//! The pass reads the file one time from a page to the end. It validates
//! UTF-8, scans each page into a summary, and reports the summaries in
//! batches. The event loop appends each batch to the page index of the buffer
//! that the batch names.

use std::io;
use std::ops::ControlFlow;
use std::str;
use std::sync::Arc;

use kvim_core::{BufferGeneration, FileOffset, PAGE_BYTES, PageNumber, PageSummary};
use tokio_util::sync::CancellationToken;

use super::file::{PagedFile, page_checksum};
use crate::buffer::BufferId;
use crate::file::FileIdentity;

/// The pages of one batch of the index pass.
///
/// This is a buffer size, not a limit: one batch covers 16 MiB of the file, so
/// the load state of a buffer moves in steps of that size.
pub const INDEX_BATCH_PAGES: usize = 256;

/// One index pass over an open file.
///
/// The buffer and its generation are the identity of the pass. The loop drops
/// a batch of another generation. The cancellation token belongs to the
/// buffer: `Ctrl-C` and a closed buffer cancel it. The pass has no deadline
/// (D-023).
#[derive(Clone, Debug)]
pub struct IndexRequest {
    /// The buffer that the pass loads.
    pub buffer: BufferId,
    /// The generation of the buffer text.
    pub generation: BufferGeneration,
    /// The open file.
    pub file: Arc<PagedFile>,
    /// The first page to read. A pass after a growth starts at the old last
    /// page while that page is short, and at the page behind it otherwise.
    pub first: PageNumber,
}

/// The summaries of some pages in file order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexBatch {
    /// The buffer of the pass.
    pub buffer: BufferId,
    /// The generation of the buffer text.
    pub generation: BufferGeneration,
    /// The page of the first summary.
    pub first: PageNumber,
    /// The summaries, for [`kvim_core::PageIndex::extend`].
    pub summaries: Vec<PageSummary>,
    /// The bytes of the file in front of the end of this batch.
    pub read_bytes: u64,
    /// The size of the file when the batch was read.
    pub total_bytes: u64,
}

/// How an index pass ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexOutcome {
    /// The pass reached the end of the file.
    Complete {
        /// The size and the time of the file behind the last read.
        identity: FileIdentity,
    },
    /// The owner cancelled the pass. The reported batches stay valid.
    Cancelled,
    /// The file is not UTF-8. The reported batches end in front of that byte.
    NotUtf8 {
        /// The offset of the first byte that is no text.
        offset: FileOffset,
    },
    /// The file became shorter than it was at the start of the pass.
    Shrunk {
        /// The size at the start of the pass.
        expected: u64,
        /// The bytes that the pass read.
        found: u64,
    },
    /// The file changed in place during the pass, so the reported summaries
    /// can describe mixed bytes.
    Changed,
    /// The system refused a read.
    Io(io::ErrorKind),
}

/// The end of one index pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IndexEnd {
    /// The buffer of the pass.
    pub buffer: BufferId,
    /// The generation of the buffer text.
    pub generation: BufferGeneration,
    /// How the pass ended.
    pub outcome: IndexOutcome,
}

/// The first bytes of a character that the next page completes.
#[derive(Clone, Copy, Default)]
struct Carry {
    bytes: [u8; 4],
    len: usize,
}

/// Returns the number of bytes of a character from its first byte.
const fn char_width(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xFF => 4,
        _ => 1,
    }
}

impl Carry {
    /// Returns the incomplete character at the end of `bytes`, which is the
    /// last three bytes of valid text at most.
    fn at_end_of(bytes: &[u8]) -> Self {
        let mut carry = Self::default();
        for start in bytes.len().saturating_sub(3)..bytes.len() {
            let tail = &bytes[start..];
            if tail[0] & 0xC0 != 0x80 && char_width(tail[0]) > tail.len() {
                carry.bytes[..tail.len()].copy_from_slice(tail);
                carry.len = tail.len();
                break;
            }
        }
        carry
    }

    /// Validates one page behind this carry and leaves the carry of the page.
    ///
    /// # Errors
    ///
    /// Returns the offset of the first invalid byte, counted from the start
    /// of the page. It is negative when the carried bytes are invalid.
    fn validate(&mut self, page: &[u8]) -> Result<(), isize> {
        let mut skip = 0;
        if self.len > 0 {
            let width = char_width(self.bytes[0]);
            skip = (width - self.len).min(page.len());
            self.bytes[self.len..self.len + skip].copy_from_slice(&page[..skip]);
            let held = self.len + skip;
            match str::from_utf8(&self.bytes[..held]) {
                Ok(_) => {}
                // The page is too short to end the character.
                Err(error) if error.error_len().is_none() && held < width => {
                    self.len = held;
                    return Ok(());
                }
                Err(_) => return Err(-(self.len as isize)),
            }
            self.len = 0;
        }
        match str::from_utf8(&page[skip..]) {
            Ok(_) => Ok(()),
            Err(error) if error.error_len().is_none() => {
                let tail = &page[skip + error.valid_up_to()..];
                self.bytes[..tail.len()].copy_from_slice(tail);
                self.len = tail.len();
                Ok(())
            }
            Err(error) => Err((skip + error.valid_up_to()) as isize),
        }
    }
}

/// One part of an index pass: the batches that one worker run read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexChunk {
    /// The batches in file order.
    pub batches: Vec<IndexBatch>,
    /// The end of the pass, or `None` while pages behind the chunk wait for
    /// the next run.
    pub end: Option<IndexEnd>,
}

impl IndexRequest {
    /// Runs one part of the pass: one batch, and the rest of the file when
    /// that batch reaches its end.
    ///
    /// The event loop applies the chunk and starts the next one at the page
    /// behind it. So the buffer grows in steps, one worker run holds one
    /// batch, and no queue of batches exists. The call blocks. Run it on a
    /// worker only.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use std::sync::Arc;
    ///
    /// use cap_std::ambient_authority;
    /// use cap_std::fs::Dir;
    /// use kvim_core::{BufferGeneration, PageIndex, PageNumber};
    /// use kvim_workspace::{BufferId, IndexRequest, PagedFile};
    /// use tokio_util::sync::CancellationToken;
    ///
    /// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
    /// let (file, _) = PagedFile::open(&directory, Path::new("syslog"))?;
    /// let file = Arc::new(file);
    /// let mut index = PageIndex::new();
    /// loop {
    ///     let request = IndexRequest {
    ///         buffer: BufferId::new(1),
    ///         generation: BufferGeneration::default(),
    ///         file: Arc::clone(&file),
    ///         first: PageNumber::new(index.page_count()),
    ///     };
    ///     let chunk = request.run_chunk(&CancellationToken::new());
    ///     for batch in chunk.batches {
    ///         index.extend(batch.first, batch.summaries).expect("the batches ascend");
    ///     }
    ///     if chunk.end.is_some() {
    ///         break;
    ///     }
    /// }
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn run_chunk(self, cancellation: &CancellationToken) -> IndexChunk {
        let mut batches = Vec::new();
        let mut more = false;
        let end = self.run(cancellation, |batch| {
            // A batch with a short last page is the end of the file. The
            // pass itself decides there, so the chunk never ends on it.
            more = batch.summaries.len() == INDEX_BATCH_PAGES
                && batch.read_bytes
                    == (batch.first.get() + INDEX_BATCH_PAGES as u64) * PAGE_BYTES as u64;
            batches.push(batch);
            if more {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        IndexChunk {
            batches,
            end: (!more).then_some(end),
        }
    }

    /// Runs the pass and hands each batch to `report`.
    ///
    /// `report` returns [`ControlFlow::Break`] when its receiver is gone, and
    /// the pass ends as cancelled. The pass checks the cancellation at each
    /// page. The call blocks. Run it on a worker only.
    ///
    /// A file that grows during the pass is read to its new end.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::ops::ControlFlow;
    /// use std::path::Path;
    /// use std::sync::Arc;
    ///
    /// use cap_std::ambient_authority;
    /// use cap_std::fs::Dir;
    /// use kvim_core::{BufferGeneration, PageIndex, PageNumber};
    /// use kvim_workspace::{BufferId, IndexOutcome, IndexRequest, PagedFile};
    /// use tokio_util::sync::CancellationToken;
    ///
    /// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
    /// let (file, _) = PagedFile::open(&directory, Path::new("syslog"))?;
    /// let request = IndexRequest {
    ///     buffer: BufferId::new(1),
    ///     generation: BufferGeneration::default(),
    ///     file: Arc::new(file),
    ///     first: PageNumber::new(0),
    /// };
    /// let mut index = PageIndex::new();
    /// let end = request.run(&CancellationToken::new(), |batch| {
    ///     index.extend(batch.first, batch.summaries).expect("the batches ascend");
    ///     ControlFlow::Continue(())
    /// });
    /// assert!(matches!(end.outcome, IndexOutcome::Complete { .. }));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn run(
        self,
        cancellation: &CancellationToken,
        report: impl FnMut(IndexBatch) -> ControlFlow<()>,
    ) -> IndexEnd {
        IndexEnd {
            buffer: self.buffer,
            generation: self.generation,
            outcome: self
                .pass(cancellation, report)
                .unwrap_or_else(|error| IndexOutcome::Io(error.kind())),
        }
    }

    fn pass(
        &self,
        cancellation: &CancellationToken,
        mut report: impl FnMut(IndexBatch) -> ControlFlow<()>,
    ) -> io::Result<IndexOutcome> {
        let started = self.file.identity()?;
        let mut total = started.len_bytes;
        let mut page = self.first;
        let mut consumed = page.start().get();
        let mut carry = Carry::default();
        if consumed > 0 {
            let mut before = [0; 3];
            let from = FileOffset::new(consumed - before.len() as u64);
            let read = self.file.read_at(from, &mut before)?;
            carry = Carry::at_end_of(&before[..read]);
        }
        let mut bytes = vec![0; PAGE_BYTES];
        loop {
            let mut batch = IndexBatch {
                buffer: self.buffer,
                generation: self.generation,
                first: page,
                summaries: Vec::with_capacity(INDEX_BATCH_PAGES),
                read_bytes: consumed,
                total_bytes: total,
            };
            let mut end = None;
            let mut at_file_end = false;
            let mut carry_before_page = carry;
            while batch.summaries.len() < INDEX_BATCH_PAGES {
                if cancellation.is_cancelled() {
                    end = Some(IndexOutcome::Cancelled);
                    break;
                }
                carry_before_page = carry;
                let read = self.file.read_at(page.start(), &mut bytes)?;
                let text = &bytes[..read];
                if let Err(invalid) = carry.validate(text) {
                    // The index ends in front of the byte that is no text.
                    let valid = &text[..invalid.max(0) as usize];
                    if !valid.is_empty() {
                        batch
                            .summaries
                            .push(PageSummary::scan(valid, page_checksum(valid)));
                    }
                    let offset = page.start().get().saturating_add_signed(invalid as i64);
                    batch.read_bytes = page.start().get() + valid.len() as u64;
                    end = Some(IndexOutcome::NotUtf8 {
                        offset: FileOffset::new(offset),
                    });
                    break;
                }
                if read > 0 {
                    batch
                        .summaries
                        .push(PageSummary::scan(text, page_checksum(text)));
                    consumed = page.start().get() + read as u64;
                    batch.read_bytes = consumed;
                }
                if read < PAGE_BYTES {
                    at_file_end = true;
                    break;
                }
                page = PageNumber::new(page.get() + 1);
            }
            batch.total_bytes = total.max(consumed);
            if !batch.summaries.is_empty() && report(batch).is_break() {
                return Ok(IndexOutcome::Cancelled);
            }
            if let Some(end) = end {
                return Ok(end);
            }
            if !at_file_end {
                continue;
            }
            // The size is read behind the last read, so no growth is lost.
            let now = self.file.identity()?;
            total = total.max(now.len_bytes);
            if now.len_bytes > consumed {
                // The file grew during the pass. The short page is read again.
                carry = carry_before_page;
                continue;
            }
            return Ok(if consumed < started.len_bytes {
                IndexOutcome::Shrunk {
                    expected: started.len_bytes,
                    found: consumed,
                }
            } else if carry.len > 0 {
                IndexOutcome::NotUtf8 {
                    offset: FileOffset::new(consumed - carry.len as u64),
                }
            } else if now.len_bytes == started.len_bytes && now.modified != started.modified {
                IndexOutcome::Changed
            } else {
                IndexOutcome::Complete { identity: now }
            });
        }
    }
}
