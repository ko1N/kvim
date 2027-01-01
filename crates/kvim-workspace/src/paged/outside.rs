//! The outside change of a large file.
//!
//! A reload check of a large buffer reads no text. It compares the file at
//! the path with the open file of the buffer and names what happened
//! (`docs/large-files.md`, Outside Changes).

use std::sync::Arc;

use super::file::PagedFile;
use super::service::PageWant;
use crate::file::FileIdentity;

/// What a reload check compares a large buffer with.
#[derive(Clone, Debug)]
pub struct LargeCheck {
    /// The file state that the buffer recorded.
    pub recorded: Option<FileIdentity>,
    /// The open file that the text of the buffer reads.
    pub file: Arc<PagedFile>,
    /// The last page of the page index. A file that only grew still holds it.
    pub last: Option<PageWant>,
    /// Whether the buffer holds unsaved changes.
    pub modified: bool,
}

/// What another program did to the file of a large buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LargeChange {
    /// The path holds the recorded state.
    Unchanged,
    /// The path holds no file.
    Missing,
    /// The file holds its old bytes and more bytes behind them.
    Grown(FileIdentity),
    /// Another file has the path. The open file still holds the old bytes.
    Replaced,
    /// The file changed in place. Its pages can hold other bytes now.
    InPlace,
    /// The file is shorter than it was.
    Shrunk,
}

impl LargeCheck {
    /// Names the change from the recorded state to `current`, the state of
    /// the file at the path.
    ///
    /// A growth reads the old last page and compares it with its checksum.
    /// The call blocks. Run it on a worker only.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use std::sync::Arc;
    ///
    /// use cap_std::ambient_authority;
    /// use cap_std::fs::Dir;
    /// use kvim_workspace::{LargeChange, LargeCheck, PagedFile};
    ///
    /// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
    /// let (file, identity) = PagedFile::open(&directory, Path::new("syslog"))?;
    /// let check = LargeCheck {
    ///     recorded: Some(identity),
    ///     file: Arc::new(file),
    ///     last: None,
    ///     modified: false,
    /// };
    /// assert_eq!(check.classify(Some(identity)), LargeChange::Unchanged);
    /// assert_eq!(check.classify(None), LargeChange::Missing);
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn classify(&self, current: Option<FileIdentity>) -> LargeChange {
        let Some(current) = current else {
            return LargeChange::Missing;
        };
        if self.recorded == Some(current) {
            return LargeChange::Unchanged;
        }
        if current.node != self.file.node() {
            return LargeChange::Replaced;
        }
        let recorded = self.recorded.map_or(0, |recorded| recorded.len_bytes);
        if current.len_bytes < recorded {
            return LargeChange::Shrunk;
        }
        let kept = self.last.is_none_or(|last| {
            self.file
                .read_page(last.page, last.len, last.checksum)
                .is_ok()
        });
        if current.len_bytes > recorded && kept {
            LargeChange::Grown(current)
        } else {
            LargeChange::InPlace
        }
    }
}
