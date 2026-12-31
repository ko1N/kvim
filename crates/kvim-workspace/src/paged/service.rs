//! One read of the page service.

use std::sync::Arc;

use kvim_core::{BufferRevision, PageIndex, PageNumber};
use tokio_util::sync::CancellationToken;

use super::file::{PageReadError, PagedFile};
use crate::buffer::BufferId;
use crate::file::FileNode;

/// One page that a request reads, as the page index recorded it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageWant {
    /// The page.
    pub page: PageNumber,
    /// The bytes of the page.
    pub len: usize,
    /// The checksum of the page.
    pub checksum: u64,
}

impl PageWant {
    /// Returns the record of one page of the index, or `None` for a page that
    /// the index does not hold.
    #[must_use]
    pub fn of(index: &PageIndex, page: PageNumber) -> Option<Self> {
        let totals = index.totals(page)?;
        Some(Self {
            page,
            len: index.page_len(page),
            checksum: totals.checksum,
        })
    }
}

/// A read of some pages of one large buffer.
///
/// The buffer and the revision are the identity of the request, so the loop
/// drops a result of an older text. `node` is the file that the buffer
/// recorded. The window that asks owns the cancellation token, and its newer
/// request cancels this one. The request has no deadline (D-023). The window
/// bounds the pages: its rows and one page on each side.
#[derive(Clone, Debug)]
pub struct PageRequest {
    /// The buffer that reads.
    pub buffer: BufferId,
    /// The revision of the buffer text.
    pub revision: BufferRevision,
    /// The file that the buffer recorded at its open.
    pub node: FileNode,
    /// The open file.
    pub file: Arc<PagedFile>,
    /// The pages to read, in the order of the read.
    pub pages: Vec<PageWant>,
}

/// The pages that one request read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageResult {
    /// The buffer of the request.
    pub buffer: BufferId,
    /// The revision of the request.
    pub revision: BufferRevision,
    /// The pages in front of the first failure, each checked against its
    /// checksum.
    pub pages: Vec<(PageNumber, Arc<[u8]>)>,
    /// Why the read stopped in front of the last page.
    pub failure: Option<PageReadError>,
}

impl PageRequest {
    /// Reads the pages with positioned reads.
    ///
    /// The read checks the cancellation at each page. The call blocks. Run it
    /// on a worker only.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use std::sync::Arc;
    ///
    /// use cap_std::ambient_authority;
    /// use cap_std::fs::Dir;
    /// use kvim_core::{BufferRevision, PageIndex, PageNumber};
    /// use kvim_workspace::{BufferId, PageRequest, PageWant, PagedFile};
    /// use tokio_util::sync::CancellationToken;
    ///
    /// # fn index_of(_: &PagedFile) -> PageIndex { PageIndex::new() }
    /// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
    /// let (file, identity) = PagedFile::open(&directory, Path::new("syslog"))?;
    /// let index = index_of(&file);
    /// let request = PageRequest {
    ///     buffer: BufferId::new(1),
    ///     revision: BufferRevision::default(),
    ///     node: identity.node,
    ///     pages: PageWant::of(&index, PageNumber::new(0)).into_iter().collect(),
    ///     file: Arc::new(file),
    /// };
    /// let result = request.run(&CancellationToken::new());
    /// assert_eq!(result.failure, None);
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn run(self, cancellation: &CancellationToken) -> PageResult {
        let mut result = PageResult {
            buffer: self.buffer,
            revision: self.revision,
            pages: Vec::with_capacity(self.pages.len()),
            failure: None,
        };
        if self.file.node() != self.node {
            result.failure = Some(PageReadError::OtherFile);
            return result;
        }
        for want in self.pages {
            if cancellation.is_cancelled() {
                result.failure = Some(PageReadError::Cancelled);
                break;
            }
            match self.file.read_page(want.page, want.len, want.checksum) {
                Ok(bytes) => result.pages.push((want.page, bytes)),
                Err(error) => {
                    result.failure = Some(error);
                    break;
                }
            }
        }
        result
    }
}
