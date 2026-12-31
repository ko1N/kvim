//! A page source over bytes in memory.

use std::sync::Arc;

use super::page_index::{PageIndex, PageNumber, PageSummary};
use super::piece::PageSource;
use super::residency::{NotResident, PAGE_BYTES, TextRead};

/// The pages of a text that the caller holds in memory.
///
/// A test, an example, and a host without a file use it as the
/// [`PageSource`] of a [`PagedText`](crate::PagedText). Every page is
/// resident, and every checksum is zero.
///
/// # Examples
///
/// ```
/// use kvim_core::{MemoryPages, PAGE_BYTES, PageNumber, PageSource};
///
/// let pages = MemoryPages::new(&vec![b'x'; PAGE_BYTES + 1]);
/// assert_eq!(pages.index().page_count(), 2);
/// assert_eq!(pages.page(PageNumber::new(1)).as_deref(), Ok(&b"x"[..]));
/// ```
#[derive(Clone, Debug)]
pub struct MemoryPages {
    pages: Vec<Arc<[u8]>>,
}

impl MemoryPages {
    /// Splits UTF-8 text into pages.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        Self {
            pages: bytes.chunks(PAGE_BYTES).map(Arc::from).collect(),
        }
    }

    /// Returns the summary of each page in file order.
    #[must_use]
    pub fn summaries(&self) -> Vec<PageSummary> {
        self.pages
            .iter()
            .map(|page| PageSummary::scan(page, 0))
            .collect()
    }

    /// Returns the index of every page.
    #[must_use]
    pub fn index(&self) -> PageIndex {
        let mut index = PageIndex::new();
        index
            .extend(PageNumber::new(0), self.summaries())
            .expect("chunks of one text are full pages and one last page");
        index
    }
}

impl PageSource for MemoryPages {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        usize::try_from(page.get())
            .ok()
            .and_then(|page| self.pages.get(page))
            .cloned()
            .ok_or(NotResident)
    }
}
