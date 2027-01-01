//! The large buffers of the session: their files, their loads, and their pages.
//!
//! A file above the threshold opens with the paged storage. The event loop
//! holds the pieces, the page index, and the pages that the windows pin. This
//! unit owns the file side of each such buffer and three kinds of work, which
//! all run on workers (`docs/large-files.md`):
//!
//! - [`IndexJob`] reads the next part of the page index. The buffer grows with
//!   each part, so one job holds one batch and no queue of batches exists.
//! - [`PinJob`] reads the pages of the lines that the windows show.
//! - A command that reaches other text runs as a far command. [`LargeAccess`]
//!   gives its worker the file.
//!
//! A command that reaches the end of a running load waits for the load
//! ([`LoadWait`]), and `Ctrl-C` stops that wait (D-023).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use kvim_core::{
    BufferGeneration, BufferRevision, PAGE_BYTES, PageIndex, PageNumber, PageSource, TextBuffer,
    TextRead, VisibleText,
};
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, IndexChunk, IndexOutcome, IndexRequest, LargeFile, PagedFile, ResidentPages,
    WorkerPages, write_page_index,
};

use crate::session::large_restore::{LargeRestores, RestoreJob, RestoreResult};
use crate::session::line_colors::{LineColorJob, LineColorResult};
use crate::session::residency::EditRequest;

/// The features that a large file does not have, for the notice of its open.
pub(crate) const LARGE_FILE_NOTE: &str = "large file: no language server, no formatter, no commit marks, \
     no merge of outside changes, and no syntax tree";

/// The message of an edit of a large buffer whose load did not end.
pub(crate) const LARGE_READ_ONLY_NOTE: &str =
    "the buffer is read-only, because its file did not load completely";

/// The message of a save of a large buffer.
pub(crate) const LARGE_SAVE_NOTE: &str = "kvim cannot save a large file yet";

/// The pages that one worker run read, with their bytes.
pub(crate) type ReadPages = Vec<(PageNumber, Arc<[u8]>)>;

/// How far the load of one large buffer is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoadState {
    /// The index pass runs. The values are bytes of the file.
    Running { read: u64, total: u64 },
    /// The pass ended in front of the end of the file. The loaded part stays.
    Stopped,
    /// The index holds the complete file.
    Complete,
}

/// The file of one large buffer for a worker.
#[derive(Clone, Debug)]
pub(crate) struct LargeAccess {
    file: Arc<PagedFile>,
    pages: Arc<ResidentPages>,
    /// Stops the reads of [`LargeAccess::worker_copy`] when the buffer closes.
    closed: CancellationToken,
}

impl LargeAccess {
    /// Returns a copy of `text` whose pages a worker reads from the file.
    ///
    /// A server open, a formatter run, and a commit difference read the whole
    /// text of a large buffer below the threshold through it. A close of the
    /// buffer stops each later page read.
    pub(crate) fn worker_copy(&self, text: &TextBuffer) -> TextBuffer {
        let index = text
            .paged_text()
            .map(|paged| paged.index().clone())
            .unwrap_or_default();
        let pages = WorkerPages::new(
            Arc::clone(&self.file),
            index,
            Some(Arc::clone(&self.pages)),
            self.closed.clone(),
        );
        text.with_page_source(Arc::new(pages))
    }

    /// Gives `text` a page source that reads each page from the file and
    /// records it.
    fn attach(&self, text: &mut TextBuffer, cancellation: &CancellationToken) -> Arc<Recorder> {
        let index = text
            .paged_text()
            .map(|paged| paged.index().clone())
            .unwrap_or_default();
        let recorder = Arc::new(Recorder {
            pages: WorkerPages::new(
                Arc::clone(&self.file),
                index,
                Some(Arc::clone(&self.pages)),
                cancellation.clone(),
            ),
            record: Mutex::new(None),
        });
        if let Some(paged) = text.paged_text_mut() {
            paged.set_page_source(Arc::clone(&recorder) as Arc<dyn PageSource>);
        }
        recorder
    }

    /// Returns a copy of `text` that reads each page from the file, for a
    /// recovery checkpoint on a worker.
    pub(crate) fn worker_text(
        &self,
        text: &TextBuffer,
        cancellation: &CancellationToken,
    ) -> TextBuffer {
        let index = text
            .paged_text()
            .map(|paged| paged.index().clone())
            .unwrap_or_default();
        text.with_page_source(Arc::new(WorkerPages::new(
            Arc::clone(&self.file),
            index,
            Some(Arc::clone(&self.pages)),
            cancellation.clone(),
        )))
    }

    /// Gives `text` the page source of the event loop again.
    fn detach(&self, text: &mut TextBuffer) {
        if let Some(paged) = text.paged_text_mut() {
            paged.set_page_source(Arc::clone(&self.pages) as Arc<dyn PageSource>);
        }
    }

    /// Runs `run` over `text` with a page source that reads the file.
    ///
    /// Then it reads the pages of `lines` and one page on each side, and
    /// returns them. The event loop pins them before the view changes. `lines`
    /// sees the text as `run` left it.
    pub(crate) fn on_worker<T>(
        &self,
        text: &mut TextBuffer,
        cancellation: &CancellationToken,
        run: impl FnOnce(&mut TextBuffer) -> T,
        lines: impl FnOnce(&T, &TextBuffer) -> Vec<VisibleText>,
    ) -> (T, Option<ReadPages>) {
        let recorder = self.attach(text, cancellation);
        let value = run(text);
        let wanted = lines(&value, text);
        *recorder
            .record
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(BTreeMap::new());
        let read = text.paged_text().is_none_or(|paged| {
            wanted
                .into_iter()
                .all(|visible| paged.read_around(&visible).is_ok())
        });
        let pages = recorder
            .record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .filter(|_| read)
            .map(|pages| {
                pages
                    .into_iter()
                    .map(|(page, bytes)| (PageNumber::new(page), bytes))
                    .collect()
            });
        self.detach(text);
        (value, pages)
    }
}

/// A page source of a worker that keeps each page that it returns.
///
/// It records while the pages of a view are read. The lines of the view and
/// one page on each side bound the record.
#[derive(Debug)]
struct Recorder {
    pages: WorkerPages,
    record: Mutex<Option<BTreeMap<u64, Arc<[u8]>>>>,
}

impl PageSource for Recorder {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        let bytes = self.pages.page(page)?;
        if let Some(record) = self
            .record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            record.insert(page.get(), Arc::clone(&bytes));
        }
        Ok(bytes)
    }
}

/// One part of the index pass of one buffer.
#[derive(Debug)]
pub(crate) struct IndexJob {
    request: IndexRequest,
    /// The index in front of this part, and the file of the stored index.
    /// The job that reaches the end of the file writes the complete index.
    index: PageIndex,
    store: Option<PathBuf>,
}

/// The lines of one buffer whose pages the windows need.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PinKey {
    buffer: BufferId,
    revision: BufferRevision,
    lines: Vec<VisibleText>,
}

/// One read of the pages that the windows of one buffer show.
#[derive(Debug)]
pub(crate) struct PinJob {
    key: PinKey,
    text: TextBuffer,
    access: LargeAccess,
}

/// One job of this unit for a worker.
#[derive(Debug)]
pub(crate) enum LargeJob {
    Index(Box<IndexJob>),
    Pins(Box<PinJob>),
    /// The line-engine colors of the visible lines. A whole file whose first
    /// analysis is late takes the same job.
    Colors(Box<LineColorJob>),
    /// The restore of a recovery record over the present file. It shares
    /// the slot of the page reads.
    Restore(Box<RestoreJob>),
}

/// The slot of one kind of [`LargeJob`]. Each kind runs one job at a time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LargeSlot {
    Index,
    Pages,
    Colors,
}

/// The result of one [`LargeJob`].
#[derive(Debug)]
pub(crate) enum LargeResult {
    Index {
        buffer: BufferId,
        generation: BufferGeneration,
        chunk: IndexChunk,
    },
    Pins {
        key: PinKey,
        /// The pages, or `None` when a read failed or was cancelled.
        pages: Option<ReadPages>,
    },
    Colors(Box<LineColorResult>),
    Restore(Box<RestoreResult>),
}

impl LargeJob {
    /// Runs the job. The call blocks and reads the file, so only a worker
    /// calls it. It checks the cancel signal at each page.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> LargeResult {
        match self {
            Self::Index(job) => {
                let IndexJob {
                    request,
                    mut index,
                    store,
                } = *job;
                let (buffer, generation) = (request.buffer, request.generation);
                let chunk = request.run_chunk(cancellation);
                if let (Some(IndexOutcome::Complete { identity }), Some(store)) =
                    (chunk.end.map(|end| end.outcome), store)
                {
                    let fits = chunk
                        .batches
                        .iter()
                        .all(|batch| index.extend(batch.first, batch.summaries.clone()).is_ok());
                    if fits {
                        // The stored index saves the next open its pass. A
                        // failed write costs that pass and nothing else.
                        let _stored = write_page_index(&store, &identity, &index);
                    }
                }
                LargeResult::Index {
                    buffer,
                    generation,
                    chunk,
                }
            }
            Self::Pins(job) => {
                let PinJob {
                    key,
                    mut text,
                    access,
                } = *job;
                let lines = key.lines.clone();
                let ((), pages) = access.on_worker(&mut text, cancellation, |_| (), |(), _| lines);
                LargeResult::Pins { key, pages }
            }
            Self::Colors(job) => LargeResult::Colors(Box::new(job.run(cancellation))),
            Self::Restore(job) => LargeResult::Restore(Box::new(job.run(cancellation))),
        }
    }

    /// Returns the slot of the job.
    pub(crate) const fn slot(&self) -> LargeSlot {
        match self {
            Self::Index(_) => LargeSlot::Index,
            Self::Pins(_) => LargeSlot::Pages,
            Self::Colors(_) => LargeSlot::Colors,
            Self::Restore(_) => LargeSlot::Pages,
        }
    }
}

/// One command that waits for the load of its buffer.
#[derive(Clone, Debug)]
pub(crate) struct LoadWait {
    pub(crate) buffer: BufferId,
    pub(crate) window: WindowId,
    pub(crate) request: EditRequest,
    /// The number of the run that reached the end of the loaded part.
    pub(crate) run: u8,
    /// The pages that the index held then.
    pages: u64,
}

/// The file side of one large buffer.
#[derive(Debug)]
struct LargeBuffer {
    access: LargeAccess,
    /// The file of the stored page index, with a state directory.
    store: Option<PathBuf>,
    load: LoadState,
    /// Whether the buffer refuses each edit.
    read_only: bool,
    /// The cancel signal of the recovery checkpoints, which a close gives.
    closed: CancellationToken,
    /// The lines whose pages the cache pins, or whose read failed.
    pinned: Option<PinKey>,
}

/// The large buffers of the session and their work.
#[derive(Debug, Default)]
pub(crate) struct LargeFiles {
    buffers: BTreeMap<BufferId, LargeBuffer>,
    /// The buffer whose index job runs. One job runs for the session, so the
    /// loads of several buffers take turns.
    index_running: Option<BufferId>,
    /// The buffer that the last index job loaded.
    index_last: Option<BufferId>,
    /// The pin job that runs.
    pins_running: Option<PinKey>,
    /// The command that waits for a load.
    wait: Option<LoadWait>,
    /// The restores of recovery records. Their jobs share the slot of the
    /// page reads.
    pub(crate) restores: LargeRestores,
}

/// What the end of one part of an index pass means for its buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoadEnd {
    /// More pages wait.
    Running,
    /// The index holds the complete file.
    Complete,
    /// The load ended early. The loaded part stays as a read-only buffer.
    Stopped(IndexOutcome),
}

impl LargeFiles {
    /// Records the file side of one buffer that the file lane opened.
    pub(crate) fn insert(&mut self, buffer: BufferId, file: LargeFile, store: Option<PathBuf>) {
        let (load, read_only) = match file.end {
            None => (
                LoadState::Running {
                    read: file.read_bytes,
                    total: file.total_bytes,
                },
                false,
            ),
            Some(IndexOutcome::Complete { .. }) => (LoadState::Complete, false),
            Some(_) => (LoadState::Stopped, true),
        };
        self.buffers.insert(
            buffer,
            LargeBuffer {
                access: LargeAccess {
                    file: file.file,
                    pages: file.pages,
                    closed: CancellationToken::new(),
                },
                store,
                load,
                read_only,
                closed: CancellationToken::new(),
                pinned: None,
            },
        );
    }

    /// Forgets one buffer that closed. Its jobs then apply nothing.
    pub(crate) fn remove(&mut self, buffer: BufferId) {
        if let Some(large) = self.buffers.remove(&buffer) {
            large.access.closed.cancel();
            large.closed.cancel();
        }
        if self.wait.as_ref().is_some_and(|wait| wait.buffer == buffer) {
            self.wait = None;
        }
    }

    /// Returns a copy of the text of one large buffer that a recovery
    /// checkpoint reads on a worker. A close of the buffer stops its reads.
    pub(crate) fn checkpoint_text(
        &self,
        buffer: BufferId,
        text: &TextBuffer,
    ) -> Option<TextBuffer> {
        let large = self.buffers.get(&buffer)?;
        Some(large.access.worker_text(text, &large.closed))
    }

    /// Returns the file of one large buffer for a worker.
    pub(crate) fn access(&self, buffer: BufferId) -> Option<LargeAccess> {
        self.buffers.get(&buffer).map(|large| large.access.clone())
    }

    /// Drops every page of one buffer, as a full cache does over time.
    #[cfg(test)]
    pub(crate) fn clear_pages(&self, buffer: BufferId) {
        if let Some(large) = self.buffers.get(&buffer) {
            large.access.pages.clear();
        }
    }

    /// Returns the load state of one large buffer.
    pub(crate) fn load(&self, buffer: BufferId) -> Option<LoadState> {
        self.buffers.get(&buffer).map(|large| large.load)
    }

    /// Returns the read part of a running load in percent, for the winbar.
    pub(crate) fn percent(&self, buffer: BufferId) -> Option<u8> {
        match self.load(buffer)? {
            LoadState::Running { read, total } => {
                let percent = read.saturating_mul(100).checked_div(total).unwrap_or(0);
                Some(u8::try_from(percent.min(99)).unwrap_or(99))
            }
            LoadState::Stopped | LoadState::Complete => None,
        }
    }

    /// Reports whether one buffer refuses each edit.
    pub(crate) fn is_read_only(&self, buffer: BufferId) -> bool {
        self.buffers
            .get(&buffer)
            .is_some_and(|large| large.read_only)
    }

    /// Returns the next part of an index pass, while none runs.
    ///
    /// The loads of several buffers take turns: the buffer behind the one of
    /// the last job comes first.
    pub(crate) fn take_index_job(
        &mut self,
        text_of: impl Fn(BufferId) -> Option<(BufferGeneration, PageIndex)>,
    ) -> Option<IndexJob> {
        if self.index_running.is_some() {
            return None;
        }
        let loading = |(buffer, large): (&BufferId, &LargeBuffer)| {
            matches!(large.load, LoadState::Running { .. }).then_some(*buffer)
        };
        let last = self.index_last;
        let buffer = self
            .buffers
            .iter()
            .filter_map(loading)
            .find(|buffer| last.is_none_or(|last| *buffer > last))
            .or_else(|| self.buffers.iter().find_map(loading))?;
        let large = self.buffers.get(&buffer)?;
        let (generation, index) = text_of(buffer)?;
        // A short last page is read again, because the file can have grown.
        let pages = index.page_count();
        let last_page = pages.checked_sub(1).map(PageNumber::new);
        let first = match last_page {
            Some(last) if index.page_len(last) < PAGE_BYTES => last,
            _ => PageNumber::new(pages),
        };
        self.index_running = Some(buffer);
        self.index_last = Some(buffer);
        Some(IndexJob {
            request: IndexRequest {
                buffer,
                generation,
                file: Arc::clone(&large.access.file),
                first,
            },
            index,
            store: large.store.clone(),
        })
    }

    /// Ends the index job that ran, and reports whether its buffer still
    /// takes the result.
    pub(crate) fn finish_index_job(&mut self, buffer: BufferId) -> bool {
        if self.index_running == Some(buffer) {
            self.index_running = None;
        }
        matches!(self.load(buffer), Some(LoadState::Running { .. }))
    }

    /// Ends the index job whose worker gave no result. The next call of
    /// [`LargeFiles::take_index_job`] starts the part again.
    pub(crate) fn abandon_index_job(&mut self) {
        self.index_running = None;
    }

    /// Records the load state behind one applied part.
    pub(crate) fn record_load(&mut self, buffer: BufferId, chunk: &IndexChunk) -> LoadEnd {
        let Some(large) = self.buffers.get_mut(&buffer) else {
            return LoadEnd::Running;
        };
        if let (LoadState::Running { read, total }, Some(batch)) =
            (&mut large.load, chunk.batches.last())
        {
            *read = batch.read_bytes;
            *total = batch.total_bytes;
        }
        match chunk.end.map(|end| end.outcome) {
            None => LoadEnd::Running,
            Some(IndexOutcome::Complete { .. }) => {
                large.load = LoadState::Complete;
                LoadEnd::Complete
            }
            Some(outcome) => {
                large.load = LoadState::Stopped;
                large.read_only = true;
                LoadEnd::Stopped(outcome)
            }
        }
    }

    /// Stops the load of one buffer, as `Ctrl-C` does. Reports whether one ran.
    pub(crate) fn stop_load(&mut self, buffer: BufferId) -> bool {
        let Some(large) = self.buffers.get_mut(&buffer) else {
            return false;
        };
        if !matches!(large.load, LoadState::Running { .. }) {
            return false;
        }
        large.load = LoadState::Stopped;
        large.read_only = true;
        true
    }

    /// Returns the job that reads the pages of `lines`, while none runs and
    /// the cache does not pin these lines already.
    pub(crate) fn take_pin_job(
        &mut self,
        buffer: BufferId,
        text: &TextBuffer,
        lines: Vec<VisibleText>,
    ) -> Option<PinJob> {
        if self.pins_running.is_some() || self.restores.runs() {
            return None;
        }
        let large = self.buffers.get(&buffer)?;
        let key = PinKey {
            buffer,
            revision: text.revision(),
            lines,
        };
        if large.pinned.as_ref() == Some(&key) {
            // The read of these lines ended, so a second one reads the same.
            return None;
        }
        self.pins_running = Some(key.clone());
        Some(PinJob {
            key,
            text: text.clone(),
            access: large.access.clone(),
        })
    }

    /// Ends the pin job whose worker gave no result.
    pub(crate) fn abandon_pin_job(&mut self) {
        self.pins_running = None;
        self.restores.again(None);
    }

    /// Returns the job of a restore whose buffer loaded completely, while no
    /// page read runs. `lines_of` names the lines of the windows.
    pub(crate) fn take_restore_job(
        &mut self,
        text_of: impl Fn(BufferId) -> Option<(TextBuffer, Vec<VisibleText>)>,
    ) -> Option<RestoreJob> {
        if self.pins_running.is_some() {
            return None;
        }
        let buffers = &self.buffers;
        self.restores.take_job(|buffer| {
            let large = buffers
                .get(&buffer)
                .filter(|large| large.load == LoadState::Complete)?;
            let (text, lines) = text_of(buffer)?;
            Some((text, large.access.clone(), lines))
        })
    }

    /// Takes the pages of one pin job into the cache and pins them.
    ///
    /// Reports whether the buffer still exists.
    pub(crate) fn apply_pins(&mut self, key: PinKey, pages: Option<ReadPages>) -> bool {
        if self.pins_running.as_ref() == Some(&key) {
            self.pins_running = None;
        }
        let Some(large) = self.buffers.get_mut(&key.buffer) else {
            return false;
        };
        if let Some(pages) = pages {
            pin(&large.access.pages, pages);
        }
        // A failed read keeps the key too, so the same lines ask once.
        large.pinned = Some(key);
        true
    }

    /// Takes the pages that a far command read for its view, and pins them.
    pub(crate) fn pin_pages(&mut self, buffer: BufferId, pages: ReadPages) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            pin(&large.access.pages, pages);
            large.pinned = None;
        }
    }

    /// Makes one command wait for the load of its buffer.
    pub(crate) fn wait_for_load(
        &mut self,
        buffer: BufferId,
        window: WindowId,
        request: EditRequest,
        run: u8,
        pages: u64,
    ) {
        self.wait = Some(LoadWait {
            buffer,
            window,
            request,
            run,
            pages,
        });
    }

    /// Reports whether a command waits for a load.
    pub(crate) const fn waits_for_load(&self) -> bool {
        self.wait.is_some()
    }

    /// Returns the name of the buffer-independent wait, for the notice.
    pub(crate) fn waiting_command(&self) -> Option<(&'static str, Option<u8>)> {
        let wait = self.wait.as_ref()?;
        Some((wait.request.name(), self.percent(wait.buffer)))
    }

    /// Ends the wait, as `Ctrl-C` does. Reports whether a command waited.
    pub(crate) fn stop_wait(&mut self) -> bool {
        self.wait.take().is_some()
    }

    /// Takes the waiting command when its load went on or ended.
    ///
    /// `pages` is the number of pages that the index of the buffer holds, or
    /// `None` when the load no longer runs.
    pub(crate) fn take_ready_wait(
        &mut self,
        buffer: BufferId,
        pages: Option<u64>,
    ) -> Option<LoadWait> {
        let wait = self.wait.as_ref()?;
        if wait.buffer != buffer || pages.is_some_and(|pages| pages <= wait.pages) {
            return None;
        }
        self.wait.take()
    }
}

/// Stores `pages` and makes them the pinned pages of the cache.
fn pin(cache: &ResidentPages, pages: ReadPages) {
    let numbers: Vec<PageNumber> = pages.iter().map(|(page, _)| *page).collect();
    // The pin comes first, so no new page pushes out another one of the set.
    cache.pin(numbers);
    for (page, bytes) in pages {
        cache.insert(page, bytes);
    }
}
