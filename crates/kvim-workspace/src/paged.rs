//! The file side of a large buffer: the index pass, the page reads, and the
//! page cache.
//!
//! `kvim-core` holds the piece tree and the page index and reads no file. This
//! unit reads the file for it. Each read is a plain positioned read on a
//! worker. kvim never maps the file into memory, so a file that shrinks gives
//! a short read and a typed result, never a signal (D-026).
//! `docs/large-files.md` owns the design.
//!
//! - [`PagedFile`] is the open file and its positioned reads.
//! - [`IndexRequest`] is the index pass. It reads the file in order, validates
//!   UTF-8, and reports the page summaries in batches.
//! - [`PageRequest`] is one read of the page service. It checks each page
//!   against the checksum of the index.
//! - [`ResidentPages`] is the page cache of one buffer and the page source of
//!   the event loop. [`WorkerPages`] is the page source of a worker.
//! - [`LargeFile`] is the file side of one buffer, as the open of the file lane
//!   returns it.
//! - [`write_page_index`] and [`read_page_index`] keep the index for the next
//!   open.

mod cache;
mod file;
mod index_pass;
mod open;
mod service;
mod stored_index;

pub use cache::{PAGE_CACHE_BYTES, ResidentPages, WorkerPages};
pub use file::{PageReadError, PagedFile, page_checksum};
pub use index_pass::{
    INDEX_BATCH_PAGES, IndexBatch, IndexChunk, IndexEnd, IndexOutcome, IndexRequest,
};
pub use open::LargeFile;
pub(crate) use open::open_large;
pub use service::{PageRequest, PageResult, PageWant};
pub use stored_index::{PAGE_INDEX_VERSION, page_index_path, read_page_index, write_page_index};
