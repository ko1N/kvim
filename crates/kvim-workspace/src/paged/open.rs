//! The open of a large file.
//!
//! The file lane opens the file, takes the stored page index or reads the
//! first part of the index, and returns the buffer text with its first pages.
//! The event loop then continues the index pass in chunks
//! (`docs/large-files.md`, The Path Of One Large Open).

use std::path::Path;
use std::sync::Arc;

use cap_std::fs::Dir;
use kvim_core::{
    BufferGeneration, LineEnding, PageIndex, PageNumber, PageSource, PagedText, TextBuffer,
};
use kvim_path::WorktreeRoot;
use tokio_util::sync::CancellationToken;

use super::cache::{PAGE_CACHE_BYTES, ResidentPages};
use super::file::PagedFile;
use super::index_pass::{IndexOutcome, IndexRequest};
use super::stored_index::{page_index_path, read_page_index};
use crate::buffer::BufferId;
use crate::file::{FileIdentity, FileTarget, OpenError};
use crate::named::{NamedPathError, open_outside, real_path};
use crate::request::FilePath;

/// The pages that an open reads for the first view.
///
/// Anchor: structure. A new view starts at line one. It pins the pages of its
/// rows and one page on each side, which are the first two pages.
const FIRST_VIEW_PAGES: u64 = 2;

/// The file side of one large buffer, as its open left it.
///
/// The owner of the buffer keeps it. It reads pages of `file` on workers, and
/// `pages` is the page source of the buffer text on the event loop.
#[derive(Clone, Debug)]
pub struct LargeFile {
    /// The open file.
    pub file: Arc<PagedFile>,
    /// The page cache of the buffer, which holds the pages of the first view.
    pub pages: Arc<ResidentPages>,
    /// The bytes of the file that the page index of the text covers.
    pub read_bytes: u64,
    /// The size of the file at the open.
    pub total_bytes: u64,
    /// How the index pass ended, or `None` while pages wait for it.
    pub end: Option<IndexOutcome>,
}

/// Opens the large file that `path` names and returns its text.
pub(crate) fn open_large(
    root: &Arc<WorktreeRoot>,
    path: &FilePath,
    state_directory: Option<&Path>,
) -> Result<(FileTarget, TextBuffer, FileIdentity, LargeFile), OpenError> {
    match path {
        FilePath::Contained(relative) => {
            let resolved = root.resolve(relative)?;
            let target = FileTarget::resolved(Arc::clone(root), resolved.path().clone());
            let opened = open_at(
                root.directory(),
                resolved.path().as_path(),
                &target,
                state_directory,
            )?;
            root.revalidate(relative, &resolved)?;
            Ok((target, opened.0, opened.1, opened.2))
        }
        FilePath::Named(_) => {
            let absolute = path.absolute(root);
            let target = FileTarget::of_real_path(root, real_path(&absolute)?)?;
            let opened = open_large_target(&target, state_directory)?;
            if real_path(&absolute)? != target.as_path() {
                return Err(OpenError::Named(NamedPathError::Replaced));
            }
            Ok((target, opened.0, opened.1, opened.2))
        }
    }
}

/// Opens the large file of one validated target again, as a reload does.
pub(crate) fn open_large_target(
    target: &FileTarget,
    state_directory: Option<&Path>,
) -> Result<(TextBuffer, FileIdentity, LargeFile), OpenError> {
    match target.contained() {
        Some((root, relative)) => open_at(
            root.directory(),
            relative.as_path(),
            target,
            state_directory,
        ),
        None => {
            let real = target.as_path();
            let (Some(directory), Some(name)) = (real.parent(), real.file_name()) else {
                return Err(OpenError::Named(NamedPathError::Directory));
            };
            let (directory, _) = open_outside(directory).map_err(OpenError::Read)?;
            open_at(&directory, Path::new(name), target, state_directory)
        }
    }
}

fn open_at(
    directory: &Dir,
    name: &Path,
    target: &FileTarget,
    state_directory: Option<&Path>,
) -> Result<(TextBuffer, FileIdentity, LargeFile), OpenError> {
    let (file, identity) = PagedFile::open(directory, name).map_err(OpenError::Read)?;
    let file = Arc::new(file);
    let stored = state_directory
        .and_then(|state| read_page_index(&page_index_path(state, target.as_path()), &file));
    let (index, end) = match stored {
        Some(index) => (index, Some(IndexOutcome::Complete { identity })),
        None => {
            // The buffer has no identity yet, and the chunk goes to no loop.
            let request = IndexRequest {
                buffer: BufferId::new(0),
                generation: BufferGeneration::default(),
                file: Arc::clone(&file),
                first: PageNumber::new(0),
            };
            let chunk = request.run_chunk(&CancellationToken::new());
            let mut index = PageIndex::new();
            for batch in chunk.batches {
                // The batches of one pass ascend, so each one fits the index.
                let _fits = index.extend(batch.first, batch.summaries);
            }
            (index, chunk.end.map(|end| end.outcome))
        }
    };
    let pages = Arc::new(ResidentPages::new(PAGE_CACHE_BYTES));
    let mut first = Vec::new();
    for page in (0..FIRST_VIEW_PAGES.min(index.page_count())).map(PageNumber::new) {
        let Some(totals) = index.totals(page) else {
            break;
        };
        // A page that changed since the pass stays out. The page service
        // reads it again and reports the change.
        if let Ok(bytes) = file.read_page(page, index.page_len(page), totals.checksum) {
            if first.is_empty() {
                first.extend_from_slice(&bytes);
            }
            pages.insert(page, bytes);
        }
    }
    let line_ending = LineEnding::detect(&String::from_utf8_lossy(&first));
    let read_bytes = index.text_end().get();
    let source: Arc<dyn PageSource> = Arc::clone(&pages) as _;
    let mut text = PagedText::new(index, source, line_ending);
    if matches!(
        end,
        Some(IndexOutcome::Complete { .. } | IndexOutcome::NotUtf8 { .. })
    ) {
        text.finish_load();
    }
    let large = LargeFile {
        file,
        pages,
        read_bytes,
        total_bytes: identity.len_bytes,
        end,
    };
    Ok((TextBuffer::paged(text), identity, large))
}
