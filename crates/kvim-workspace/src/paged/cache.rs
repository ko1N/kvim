//! The page cache of one large buffer, and the two page sources.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kvim_core::{NotResident, PageIndex, PageNumber, PageSource, TextRead};
use kvim_settings::LARGE_FILE_BYTES;
use tokio_util::sync::CancellationToken;

use super::file::{PageReadError, PagedFile};

/// The bytes of the page cache of one buffer.
///
/// Anchor: equal to `LARGE_FILE_BYTES`, the large-file threshold (D-046). kvim holds no more of a
/// large file in memory than of the largest whole file. Pinned pages are
/// outside the bound, because the rows of the windows bound them.
pub const PAGE_CACHE_BYTES: usize = LARGE_FILE_BYTES as usize;

#[derive(Debug)]
struct Cached {
    bytes: Arc<[u8]>,
    /// The count of the last use. The page with the lowest count leaves first.
    used: u64,
}

#[derive(Debug, Default)]
struct Cache {
    pages: BTreeMap<u64, Cached>,
    pinned: BTreeSet<u64>,
    held_bytes: usize,
    uses: u64,
}

impl Cache {
    /// Removes the pages of the oldest use until the pages without a pin fit
    /// `capacity`.
    fn evict(&mut self, capacity: usize) {
        loop {
            let unpinned = |(page, _): &(&u64, &Cached)| !self.pinned.contains(page);
            let loose: usize = self
                .pages
                .iter()
                .filter(unpinned)
                .map(|(_, cached)| cached.bytes.len())
                .sum();
            if loose <= capacity {
                return;
            }
            let oldest = self
                .pages
                .iter()
                .filter(unpinned)
                .min_by_key(|(_, cached)| cached.used)
                .map(|(page, _)| *page);
            let Some(oldest) = oldest else {
                return;
            };
            if let Some(cached) = self.pages.remove(&oldest) {
                self.held_bytes -= cached.bytes.len();
            }
        }
    }
}

/// The pages of one large buffer that the event loop holds in memory.
///
/// It is the [`PageSource`] of the buffer on the event loop: a page that it
/// holds reads at once, and every other page returns [`NotResident`]. The
/// loop inserts each page that the page service returns, and it pins the pages
/// of its windows. A pinned page never leaves. The other pages leave in the
/// order of their last use when they pass the capacity.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use kvim_core::{NotResident, PageNumber, PageSource};
/// use kvim_workspace::{PAGE_CACHE_BYTES, ResidentPages};
///
/// let pages = ResidentPages::new(PAGE_CACHE_BYTES);
/// pages.insert(PageNumber::new(3), Arc::from(&b"text\n"[..]));
/// assert_eq!(pages.page(PageNumber::new(3)).as_deref(), Ok(&b"text\n"[..]));
/// assert_eq!(pages.page(PageNumber::new(4)), Err(NotResident));
/// ```
#[derive(Debug)]
pub struct ResidentPages {
    capacity: usize,
    cache: Mutex<Cache>,
}

impl ResidentPages {
    /// Creates an empty cache that keeps `capacity_bytes` of pages without a
    /// pin. The editor passes [`PAGE_CACHE_BYTES`].
    #[must_use]
    pub fn new(capacity_bytes: usize) -> Self {
        Self {
            capacity: capacity_bytes,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The cache holds plain data, so a panic of another holder leaves it
    /// usable.
    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores the bytes of one page.
    pub fn insert(&self, page: PageNumber, bytes: Arc<[u8]>) {
        let mut cache = self.lock();
        cache.uses += 1;
        let used = cache.uses;
        cache.held_bytes += bytes.len();
        if let Some(old) = cache.pages.insert(page.get(), Cached { bytes, used }) {
            cache.held_bytes -= old.bytes.len();
        }
        cache.evict(self.capacity);
    }

    /// Replaces the pinned pages. A page that loses its pin stays until the
    /// capacity needs its place.
    pub fn pin(&self, pages: impl IntoIterator<Item = PageNumber>) {
        let mut cache = self.lock();
        cache.pinned = pages.into_iter().map(PageNumber::get).collect();
        cache.evict(self.capacity);
    }

    /// Reports whether the cache holds one page.
    #[must_use]
    pub fn holds(&self, page: PageNumber) -> bool {
        self.lock().pages.contains_key(&page.get())
    }

    /// Returns the bytes of all held pages.
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.lock().held_bytes
    }

    /// Removes every page and every pin. The owner calls it when the file
    /// changed, because no held page can be trusted then.
    pub fn clear(&self) {
        *self.lock() = Cache::default();
    }
}

impl PageSource for ResidentPages {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        let mut cache = self.lock();
        cache.uses += 1;
        let used = cache.uses;
        let cached = cache.pages.get_mut(&page.get()).ok_or(NotResident)?;
        cached.used = used;
        Ok(Arc::clone(&cached.bytes))
    }
}

/// The page source of a worker: it reads each page from the file and waits.
///
/// A command that needs far text runs on a worker over a snapshot with this
/// source. It checks the cancellation at each page, and it compares each page
/// with the checksum of the index. A page that it cannot return reads as
/// [`NotResident`], and [`WorkerPages::failure`] holds the typed cause.
#[derive(Debug)]
pub struct WorkerPages {
    file: Arc<PagedFile>,
    index: PageIndex,
    resident: Option<Arc<ResidentPages>>,
    cancellation: CancellationToken,
    failure: Mutex<Option<PageReadError>>,
    /// The pages of the last reads, newest first. A scan reads one page many
    /// times, once for each line, and this keeps it to one read of the file.
    recent: Mutex<VecDeque<(u64, Arc<[u8]>)>>,
}

/// The number of pages that one worker source keeps from its last reads.
///
/// Anchor: structure. A read names two positions, and each of them can lie on
/// the border of two pages.
const WORKER_RECENT_PAGES: usize = 4;

impl WorkerPages {
    /// Creates the source over the open file and the index of the snapshot.
    ///
    /// A page that `resident` holds needs no read.
    #[must_use]
    pub const fn new(
        file: Arc<PagedFile>,
        index: PageIndex,
        resident: Option<Arc<ResidentPages>>,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            file,
            index,
            resident,
            cancellation,
            failure: Mutex::new(None),
            recent: Mutex::new(VecDeque::new()),
        }
    }

    /// Returns why the first failed read returned no page.
    #[must_use]
    pub fn failure(&self) -> Option<PageReadError> {
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self, page: PageNumber) -> Result<Arc<[u8]>, PageReadError> {
        if self.cancellation.is_cancelled() {
            return Err(PageReadError::Cancelled);
        }
        // A last page that the file grew behind is longer now. The cache
        // still holds its old bytes until this read replaces them.
        let len = self.index.page_len(page);
        let held = self
            .resident
            .as_ref()
            .and_then(|resident| resident.page(page).ok());
        if let Some(bytes) = held.filter(|bytes| bytes.len() == len) {
            return Ok(bytes);
        }
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, bytes)) = recent.iter().find(|(number, _)| *number == page.get()) {
            return Ok(Arc::clone(bytes));
        }
        let totals = self.index.totals(page).ok_or(PageReadError::ShortRead {
            page: page.get(),
            expected: 0,
            found: 0,
        })?;
        let bytes = self
            .file
            .read_page(page, self.index.page_len(page), totals.checksum)?;
        recent.truncate(WORKER_RECENT_PAGES - 1);
        recent.push_front((page.get(), Arc::clone(&bytes)));
        Ok(bytes)
    }
}

impl PageSource for WorkerPages {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        self.read(page).map_err(|error| {
            self.failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(error);
            NotResident
        })
    }
}
