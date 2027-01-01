//! The streamed save of a large buffer.
//!
//! The worker writes the pieces of the text in order into a staged file. It
//! builds the page index of the new file during the write, so the buffer
//! reads the new file without a second pass (`docs/large-files.md`, Saving).
//!
//! A piece of the old file that covers complete pages at the same place in a
//! page keeps the summaries of these pages. On Linux the worker copies such a
//! run with `copy_file_range`, which copies no data on a file system with
//! shared extents. Each other byte passes through one page buffer.

use std::io::{self, Write as _};
use std::ops::Range;
use std::sync::Arc;

use cap_std::fs as cap_fs;
use kvim_core::{
    FileOffset, NotResident, PAGE_BYTES, PageIndex, PageNumber, PageSource, PageSummary, PagedText,
    PieceSpan, TextRead, VisibleText,
};
use rustix::fs::fstatvfs;
use rustix::io::Errno;

use super::cache::{PAGE_CACHE_BYTES, ResidentPages};
use super::file::{PagedFile, page_checksum};
use super::index_pass::INDEX_BATCH_PAGES;
use crate::file::{LoadProgress, SaveError, WriteNotice};

const PAGE: u64 = PAGE_BYTES as u64;

/// The file side of one save of a large buffer.
///
/// The request carries it beside the snapshot of the buffer text. The pieces
/// of the snapshot name bytes of `file`.
#[derive(Clone, Debug)]
pub struct LargeSave {
    /// The open file that the text of the snapshot reads.
    pub file: Arc<PagedFile>,
    /// The lines that the windows of the buffer show. The worker reads their
    /// pages from the new file, so the view shows at once behind the save.
    pub view: Vec<VisibleText>,
    /// The written part of the new file, for the wait notice.
    pub progress: LoadProgress,
}

/// The new file of one saved large buffer.
#[derive(Clone, Debug)]
pub struct LargeSaved {
    /// The open new file.
    pub file: Arc<PagedFile>,
    /// The page index of the new file.
    pub index: PageIndex,
    /// The page cache of the new file, which holds the pages of the view.
    pub pages: Arc<ResidentPages>,
    /// Whether the save wrote into the old file itself. The bytes that the
    /// older undo steps name are gone then.
    pub in_place: bool,
}

/// Refuses a save that the file system of `directory` has no space for.
///
/// The save writes a complete new file, also for one changed byte, and the
/// old file stays complete until the rename (D-046).
pub(crate) fn require_free_space(directory: &cap_fs::Dir, bytes: u64) -> io::Result<()> {
    // A file system that reports no numbers decides at the write.
    let Ok(space) = fstatvfs(directory) else {
        return Ok(());
    };
    if space.f_bavail.saturating_mul(space.f_frsize) < bytes {
        return Err(Errno::NOSPC.into());
    }
    Ok(())
}

/// The stream of one save: the new file, its index, and the open page.
struct Stream<'a> {
    out: &'a cap_fs::File,
    source: &'a PagedFile,
    /// The index of the old file, which gives the summaries of copied pages.
    old: &'a PageIndex,
    notice: &'a WriteNotice,
    progress: &'a LoadProgress,
    total: u64,
    written: u64,
    index: PageIndex,
    /// The summaries behind the index, one batch at most.
    batch: Vec<PageSummary>,
    /// The bytes of the page that is not complete yet.
    page: Vec<u8>,
    /// Whether the system refused `copy_file_range` for these files.
    plain: bool,
}

impl Stream<'_> {
    fn check_stop(&self) -> Result<(), SaveError> {
        if self.notice.stop_requested() {
            return Err(SaveError::Stopped);
        }
        self.progress.record(self.written, self.total);
        Ok(())
    }

    fn push(&mut self, summary: PageSummary) -> Result<(), SaveError> {
        self.batch.push(summary);
        if self.batch.len() >= INDEX_BATCH_PAGES {
            self.flush_batch()?;
        }
        Ok(())
    }

    fn flush_batch(&mut self) -> Result<(), SaveError> {
        let first = PageNumber::new(self.index.page_count());
        self.index
            .extend(first, self.batch.drain(..))
            .map_err(|error| SaveError::Write(io::Error::other(error)))?;
        self.check_stop()
    }

    /// Writes the open page when it is full, or at the end of the text.
    fn flush_page(&mut self, at_end: bool) -> Result<(), SaveError> {
        if self.page.len() < PAGE_BYTES && !(at_end && !self.page.is_empty()) {
            return Ok(());
        }
        let mut out = self.out;
        out.write_all(&self.page).map_err(SaveError::Write)?;
        self.written += self.page.len() as u64;
        let summary = PageSummary::scan(&self.page, page_checksum(&self.page));
        self.page.clear();
        self.push(summary)
    }

    fn add(&mut self, mut bytes: &[u8]) -> Result<(), SaveError> {
        while !bytes.is_empty() {
            let take = bytes.len().min(PAGE_BYTES - self.page.len());
            self.page.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            self.flush_page(false)?;
        }
        Ok(())
    }

    /// Copies one range of the old file through the page buffer.
    fn read_through(&mut self, mut range: Range<u64>) -> Result<(), SaveError> {
        while range.start < range.end {
            let held = self.page.len();
            let take = (range.end - range.start).min((PAGE_BYTES - held) as u64) as usize;
            self.page.resize(held + take, 0);
            let read = self
                .source
                .read_at(FileOffset::new(range.start), &mut self.page[held..])
                .map_err(SaveError::Write)?;
            if read < take {
                return Err(SaveError::Write(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the file of the buffer is shorter now",
                )));
            }
            range.start += take as u64;
            self.flush_page(false)?;
        }
        Ok(())
    }

    /// Copies complete pages of the old file to the same place in a page of
    /// the new file, without a read. Returns the end of the copied part.
    ///
    /// The last page of the range stays for the page buffer, because a
    /// summary of the index does not record how its page ends.
    fn copy_pages(&mut self, range: Range<u64>) -> Result<u64, SaveError> {
        let aligned = self.page.is_empty() && range.start.is_multiple_of(PAGE);
        let pages = ((range.end - range.start) / PAGE).saturating_sub(1);
        if !aligned || pages == 0 || self.plain {
            return Ok(range.start);
        }
        let mut at = range.start;
        let end = range.start + pages * PAGE;
        while at < end {
            // One call copies one batch at most, so the stop request and the
            // percent follow the write.
            let len = (end - at).min(INDEX_BATCH_PAGES as u64 * PAGE);
            let mut copied = 0;
            while copied < len {
                match self
                    .source
                    .copy_range_to(at + copied, len - copied, self.out)
                {
                    Ok(0) => {
                        return Err(SaveError::Write(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the file of the buffer is shorter now",
                        )));
                    }
                    Ok(count) => copied += count as u64,
                    // The system has no such copy for these files. Nothing of
                    // this batch is written, so the page buffer takes over.
                    Err(_) if copied == 0 => {
                        self.plain = true;
                        return Ok(at);
                    }
                    Err(error) => return Err(SaveError::Write(error)),
                }
            }
            for page in (at / PAGE..(at + len) / PAGE).map(PageNumber::new) {
                let summary = self.old.inner_summary(page).ok_or_else(|| {
                    SaveError::Write(io::Error::other("the page index does not hold a page"))
                })?;
                self.batch.push(summary);
            }
            at += len;
            self.written += len;
            self.flush_batch()?;
        }
        Ok(end)
    }
}

/// Writes the text of one large buffer into `out` and returns the page index
/// of the written file.
///
/// The stream checks the stop request of `notice` at each page batch. The
/// call blocks. Only the worker of a save calls it.
pub(crate) fn write_pieces(
    out: &cap_fs::File,
    text: &PagedText,
    save: &LargeSave,
    notice: &WriteNotice,
) -> Result<PageIndex, SaveError> {
    let changed = || SaveError::Write(io::Error::other("the file of the buffer changed"));
    let started = save.file.identity().map_err(SaveError::Write)?;
    // A text that still loads is a part of its file.
    if text.is_loading() || started.len_bytes < text.index().len_bytes().get() {
        return Err(changed());
    }
    let mut stream = Stream {
        out,
        source: &save.file,
        old: text.index(),
        notice,
        progress: &save.progress,
        total: text.logical_len_bytes() as u64,
        written: 0,
        index: PageIndex::new(),
        batch: Vec::with_capacity(INDEX_BATCH_PAGES),
        page: Vec::with_capacity(PAGE_BYTES),
        plain: false,
    };
    stream.check_stop()?;
    for piece in text.pieces() {
        match piece {
            PieceSpan::File(range) => {
                let range = range.start.get()..range.end.get();
                let copied = stream.copy_pages(range.clone())?;
                stream.read_through(copied..range.end)?;
            }
            PieceSpan::Added { text, range } => stream.add(&text.as_bytes()[range])?,
        }
    }
    stream.flush_page(true)?;
    stream.flush_batch()?;
    // A write into the old file during the stream can leave mixed bytes.
    let ended = save.file.identity().map_err(SaveError::Write)?;
    if ended.modified != started.modified || ended.len_bytes < started.len_bytes {
        return Err(changed());
    }
    Ok(stream.index)
}

/// A page source that reads each page from the new file and keeps it.
#[derive(Debug)]
struct Filling {
    file: Arc<PagedFile>,
    index: PageIndex,
    pages: Arc<ResidentPages>,
}

impl PageSource for Filling {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        if let Ok(bytes) = self.pages.page(page) {
            return Ok(bytes);
        }
        let totals = self.index.totals(page).ok_or(NotResident)?;
        let bytes = self
            .file
            .read_page(page, self.index.page_len(page), totals.checksum)
            .map_err(|_| NotResident)?;
        self.pages.insert(page, Arc::clone(&bytes));
        Ok(bytes)
    }
}

/// Returns the page cache of the new file with the pages of the view.
///
/// A page that does not read stays out. The page service of the event loop
/// reads it again and reports the cause.
pub(crate) fn view_pages(
    file: &Arc<PagedFile>,
    index: &PageIndex,
    text: &PagedText,
    view: &[VisibleText],
) -> Arc<ResidentPages> {
    let pages = Arc::new(ResidentPages::new(PAGE_CACHE_BYTES));
    let filling = Filling {
        file: Arc::clone(file),
        index: index.clone(),
        pages: Arc::clone(&pages),
    };
    let mut new = PagedText::new(index.clone(), Arc::new(filling), text.line_ending());
    new.finish_load();
    for visible in view {
        if new.read_around(visible).is_err() {
            break;
        }
    }
    pages
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use cap_std::ambient_authority;
    use cap_std::fs::Dir;

    use super::require_free_space;

    #[test]
    fn a_save_above_the_free_space_is_refused_with_the_message_of_the_system() {
        let directory = Dir::open_ambient_dir(".", ambient_authority()).unwrap();
        assert!(require_free_space(&directory, 1).is_ok());
        let error = require_free_space(&directory, u64::MAX).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StorageFull);
    }
}
