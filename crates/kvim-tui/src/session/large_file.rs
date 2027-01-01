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

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use kvim_core::{
    BufferGeneration, BufferRevision, PAGE_BYTES, PageIndex, PageNumber, PageSource, PagedText,
    TextBuffer, TextRead, VisibleText,
};
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, IndexChunk, IndexOutcome, IndexRequest, LargeFile, LargeSaved, LoadProgress,
    PagedFile, ResidentPages, WorkerPages, restore_large_record, write_page_index,
};

use crate::session::host_text::{HostTextJob, HostTextResult};
use crate::session::large_restore::{LargeRestores, RestoreJob, RestoreResult};
use crate::session::line_colors::{LineColorJob, LineColorResult};
use crate::session::residency::EditRequest;

/// The features that a large file does not have, for the notice of its open.
pub(crate) const LARGE_FILE_NOTE: &str = "large file: no language server, no formatter, no commit marks, \
     no merge of outside changes, and no syntax tree";

/// The message of an edit of a large buffer whose load did not end.
pub(crate) const LARGE_READ_ONLY_NOTE: &str =
    "the buffer is read-only, because kvim cannot read its complete file";

/// The message of a save of a large buffer that does not hold its file.
pub(crate) const LARGE_SAVE_NOTE: &str =
    "the buffer does not hold its complete file; a save would damage the file";

/// The warning of a write in place, which ends the undo history.
pub(crate) const LARGE_HISTORY_NOTE: &str =
    "the file was written in place, so the undo history ended";

/// The message of a write in place that ended behind a newer change.
pub(crate) const LARGE_STALE_NOTE: &str = "the file was written in place while the buffer changed;      the buffer is read-only, because its text cannot be read again";

/// The pages of one file that one worker run read, with their bytes.
#[derive(Debug, Default)]
pub(crate) struct ReadPages {
    /// The number of the file, as the text counts its files.
    file: u32,
    pages: Vec<(PageNumber, Arc<[u8]>)>,
}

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

/// One open file of a large buffer and its page cache.
#[derive(Clone, Debug)]
struct OpenFile {
    file: Arc<PagedFile>,
    pages: Arc<ResidentPages>,
}

/// The files of one large buffer for a worker.
///
/// A save writes a new file, and the older undo steps read the file in front
/// of it. So the buffer keeps each file that a state of its text names, under
/// the number that the text gives it.
#[derive(Clone, Debug)]
pub(crate) struct LargeAccess {
    files: Arc<BTreeMap<u32, OpenFile>>,
    /// Stops the reads of [`LargeAccess::worker_copy`] when the buffer closes.
    closed: CancellationToken,
}

impl LargeAccess {
    /// Returns a copy of `text` whose pages a worker reads from the files.
    ///
    /// A server open, a formatter run, a commit difference, and a recovery
    /// checkpoint read the text of a large buffer through it. A close of the
    /// buffer stops each later page read.
    pub(crate) fn worker_copy(&self, text: &TextBuffer) -> TextBuffer {
        self.worker_text(text, &self.closed)
    }

    /// Returns the page source of a worker for each file that `paged` names.
    fn worker_sources(
        &self,
        paged: &PagedText,
        cancellation: &CancellationToken,
    ) -> BTreeMap<u32, WorkerPages> {
        self.files
            .iter()
            .filter_map(|(number, open)| {
                let index = paged.file_index(*number)?.clone();
                let pages = WorkerPages::new(
                    Arc::clone(&open.file),
                    index,
                    Some(Arc::clone(&open.pages)),
                    cancellation.clone(),
                );
                Some((*number, pages))
            })
            .collect()
    }

    /// Gives `text` page sources that read each page from its file and
    /// record it.
    fn attach(
        &self,
        text: &mut TextBuffer,
        cancellation: &CancellationToken,
    ) -> BTreeMap<u32, Arc<Recorder>> {
        let Some(paged) = text.paged_text_mut() else {
            return BTreeMap::new();
        };
        let recorders: BTreeMap<u32, Arc<Recorder>> = self
            .worker_sources(paged, cancellation)
            .into_iter()
            .map(|(number, pages)| {
                let record = Mutex::new(None);
                (number, Arc::new(Recorder { pages, record }))
            })
            .collect();
        paged.set_file_sources(|number| {
            let recorder = recorders.get(&number)?;
            Some(Arc::clone(recorder) as Arc<dyn PageSource>)
        });
        recorders
    }

    /// Returns a copy of `text` that reads each page from its file, until
    /// `cancellation` stops the reads.
    pub(crate) fn worker_text(
        &self,
        text: &TextBuffer,
        cancellation: &CancellationToken,
    ) -> TextBuffer {
        let mut copy = text.clone();
        if let Some(paged) = copy.paged_text_mut() {
            let sources: BTreeMap<u32, Arc<dyn PageSource>> = self
                .worker_sources(paged, cancellation)
                .into_iter()
                .map(|(number, pages)| (number, Arc::new(pages) as Arc<dyn PageSource>))
                .collect();
            paged.set_file_sources(|number| sources.get(&number).cloned());
        }
        copy
    }

    /// Gives `text` the page sources of the event loop again.
    fn detach(&self, text: &mut TextBuffer) {
        if let Some(paged) = text.paged_text_mut() {
            paged.set_file_sources(|number| {
                let open = self.files.get(&number)?;
                Some(Arc::clone(&open.pages) as Arc<dyn PageSource>)
            });
        }
    }

    /// Runs `run` over `text` with page sources that read the files.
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
        let recorders = self.attach(text, cancellation);
        let value = run(text);
        let wanted = lines(&value, text);
        // The command can leave the text at another file, as an undo does.
        let file = text.paged_text().map_or(0, PagedText::file_number);
        let record = recorders.get(&file).map(|recorder| &recorder.record);
        if let Some(record) = record {
            *record.lock().unwrap_or_else(PoisonError::into_inner) = Some(BTreeMap::new());
        }
        let read = text.paged_text().is_none_or(|paged| {
            wanted
                .into_iter()
                .all(|visible| paged.read_around(&visible).is_ok())
        });
        let pages = record
            .and_then(|record| record.lock().unwrap_or_else(PoisonError::into_inner).take())
            .unwrap_or_default();
        let pages = read.then(|| ReadPages {
            file,
            pages: pages
                .into_iter()
                .map(|(page, bytes)| (PageNumber::new(page), bytes))
                .collect(),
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
    /// The undo file of a first load without an edit. The job that reaches
    /// the end of the file rebuilds the undo history from it.
    undo: Option<UndoRestore>,
}

/// The undo file of one large buffer and the text that its history joins.
#[derive(Debug)]
struct UndoRestore {
    path: PathBuf,
    text: TextBuffer,
    access: LargeAccess,
}

impl UndoRestore {
    /// Returns the text behind `chunk` with the history of the undo file, and
    /// the revision of the edits that it starts from.
    fn run(self, chunk: &IndexChunk) -> Option<(BufferRevision, Box<TextBuffer>)> {
        let Self {
            path,
            mut text,
            access,
        } = self;
        let revision = text.edit_revision();
        let paged = text.paged_text_mut()?;
        for batch in &chunk.batches {
            paged
                .extend_index(batch.first, batch.summaries.iter().copied())
                .ok()?;
        }
        paged.finish_load();
        let restored = restore_large_record(&path, &access.worker_copy(&text))?;
        Some((revision, Box::new(restored)))
    }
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
    /// The text read of a host. It shares the slot of the page reads.
    HostText(Box<HostTextJob>),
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
        /// The text with the history of its undo file, for the buffer that
        /// still has this revision of its edits.
        restored: Option<(BufferRevision, Box<TextBuffer>)>,
    },
    Pins {
        key: PinKey,
        /// The pages, or `None` when a read failed or was cancelled.
        pages: Option<ReadPages>,
    },
    Colors(Box<LineColorResult>),
    Restore(Box<RestoreResult>),
    HostText(Box<HostTextResult>),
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
                    undo,
                } = *job;
                let (buffer, generation) = (request.buffer, request.generation);
                let chunk = request.run_chunk(cancellation);
                let end = chunk.end.map(|end| end.outcome);
                let restored = undo
                    .filter(|_| matches!(end, Some(IndexOutcome::Complete { .. })))
                    .and_then(|undo| undo.run(&chunk));
                if let (Some(IndexOutcome::Complete { identity }), Some(store)) = (end, store) {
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
                    restored,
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
            Self::HostText(job) => LargeResult::HostText(Box::new(job.run(cancellation))),
        }
    }

    /// Returns the slot of the job.
    pub(crate) const fn slot(&self) -> LargeSlot {
        match self {
            Self::Index(_) => LargeSlot::Index,
            Self::Pins(_) => LargeSlot::Pages,
            Self::Colors(_) => LargeSlot::Colors,
            Self::Restore(_) | Self::HostText(_) => LargeSlot::Pages,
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
    /// The lines whose pages the cache pins, or whose read failed.
    pinned: Option<PinKey>,
    /// The number of the file that the path of the buffer holds, as the text
    /// counts its files. `None` behind a save that the buffer did not take.
    disk: Option<u32>,
    /// The first line that a running growth of the file adds or changes.
    growth: Option<usize>,
    /// The undo file, while the first load runs. Its end reads the file.
    undo: Option<PathBuf>,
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
    /// The buffer whose streamed save runs, and the written part of its file.
    saving: Option<(BufferId, LoadProgress)>,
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
    ///
    /// `store` is the file of the stored page index, and `undo` is the undo
    /// file of the buffer.
    pub(crate) fn insert(
        &mut self,
        buffer: BufferId,
        file: LargeFile,
        store: Option<PathBuf>,
        undo: Option<PathBuf>,
    ) {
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
                    files: Arc::new(BTreeMap::from([(
                        0,
                        OpenFile {
                            file: file.file,
                            pages: file.pages,
                        },
                    )])),
                    closed: CancellationToken::new(),
                },
                store,
                load,
                read_only,
                pinned: None,
                disk: Some(0),
                growth: None,
                undo: undo.filter(|_| load != LoadState::Complete),
            },
        );
    }

    /// Forgets one buffer that closed. Its jobs then apply nothing.
    pub(crate) fn remove(&mut self, buffer: BufferId) {
        if let Some(large) = self.buffers.remove(&buffer) {
            large.access.closed.cancel();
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
        Some(large.access.worker_copy(text))
    }

    /// Returns the file of one large buffer for a worker.
    pub(crate) fn access(&self, buffer: BufferId) -> Option<LargeAccess> {
        self.buffers.get(&buffer).map(|large| large.access.clone())
    }

    /// Drops every page of one buffer, as a full cache does over time.
    #[cfg(test)]
    pub(crate) fn clear_pages(&self, buffer: BufferId) {
        if let Some(large) = self.buffers.get(&buffer) {
            large
                .access
                .files
                .values()
                .for_each(|open| open.pages.clear());
        }
    }

    /// Returns the open file with one number, for the worker of a save.
    pub(crate) fn file(&self, buffer: BufferId, number: u32) -> Option<Arc<PagedFile>> {
        let open = self.buffers.get(&buffer)?.access.files.get(&number)?;
        Some(Arc::clone(&open.file))
    }

    /// Records the streamed save that starts, for the percent of its notice.
    pub(crate) fn start_save(&mut self, buffer: BufferId, progress: LoadProgress) {
        self.saving = Some((buffer, progress));
    }

    /// Forgets the streamed save that ended.
    pub(crate) fn end_save(&mut self) {
        self.saving = None;
    }

    /// Returns the written part of the running save of `buffer` in percent.
    pub(crate) fn save_percent(&self, buffer: BufferId) -> Option<u8> {
        let (saving, progress) = self.saving.as_ref()?;
        (*saving == buffer).then(|| progress.percent()).flatten()
    }

    /// Takes the file that a save wrote, under the number that the text gave
    /// it. The view asks for its pins again.
    pub(crate) fn adopt_saved(&mut self, buffer: BufferId, number: u32, saved: &LargeSaved) {
        let Some(large) = self.buffers.get_mut(&buffer) else {
            return;
        };
        let open = OpenFile {
            file: Arc::clone(&saved.file),
            pages: Arc::clone(&saved.pages),
        };
        Arc::make_mut(&mut large.access.files).insert(number, open);
        large.pinned = None;
        large.disk = Some(number);
    }

    /// Records that the path holds a file that the buffer does not read, as
    /// behind a save that ended after a newer change.
    pub(crate) fn forget_disk_file(&mut self, buffer: BufferId) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            large.disk = None;
        }
    }

    /// Returns the open file of the path, when the text reads that file.
    pub(crate) fn disk_file(&self, buffer: BufferId, number: u32) -> Option<Arc<PagedFile>> {
        let large = self.buffers.get(&buffer)?;
        (large.disk == Some(number))
            .then(|| self.file(buffer, number))
            .flatten()
    }

    /// Starts the load of the part that the file grew by. `line` is the
    /// first line that the part adds or changes.
    pub(crate) fn start_growth(&mut self, buffer: BufferId, line: usize, read: u64, total: u64) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            large.load = LoadState::Running { read, total };
            large.growth = Some(line);
        }
    }

    /// Takes the first line of the growth whose load ended.
    pub(crate) fn take_growth(&mut self, buffer: BufferId) -> Option<usize> {
        self.buffers.get_mut(&buffer)?.growth.take()
    }

    /// Closes each file of one buffer that no state of its text names any
    /// longer. The system then frees the space of a replaced file.
    pub(crate) fn keep_files(&mut self, buffer: BufferId, named: &BTreeSet<u32>) {
        let Some(large) = self.buffers.get_mut(&buffer) else {
            return;
        };
        if large.access.files.keys().any(|file| !named.contains(file)) {
            Arc::make_mut(&mut large.access.files).retain(|file, _| named.contains(file));
        }
    }

    /// Reports whether one buffer holds more than one open file.
    pub(crate) fn holds_old_files(&self, buffer: BufferId) -> bool {
        self.buffers
            .get(&buffer)
            .is_some_and(|large| large.access.files.len() > 1)
    }

    /// Gives a text that a worker made the page sources of the event loop,
    /// and ends the wait for the undo file of the buffer.
    pub(crate) fn take_worker_text(&mut self, buffer: BufferId, text: &mut TextBuffer) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            large.access.detach(text);
            large.undo = None;
        }
    }

    /// Makes one buffer refuse each edit.
    pub(crate) fn set_read_only(&mut self, buffer: BufferId) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            large.read_only = true;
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
        text_of: impl Fn(BufferId) -> Option<TextBuffer>,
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
        let text = text_of(buffer)?;
        let paged = text.paged_text()?;
        let generation = text.revision().generation();
        let index = paged.index().clone();
        let file = Arc::clone(&large.access.files.get(&paged.file_number())?.file);
        // An edit during the load starts a history of its own.
        let undo = large.undo.clone().filter(|_| !text.is_modified());
        let undo = undo.map(|path| UndoRestore {
            path,
            access: large.access.clone(),
            text,
        });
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
                file,
                first,
            },
            index,
            store: large.store.clone(),
            undo,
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

    /// Reports whether a job reads pages in the slot of the page reads.
    pub(crate) fn page_read_runs(&self) -> bool {
        self.pins_running.is_some() || self.restores.runs()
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
            pin(&large.access, pages);
        }
        // A failed read keeps the key too, so the same lines ask once.
        large.pinned = Some(key);
        true
    }

    /// Takes the pages that a far command read for its view, and pins them.
    pub(crate) fn pin_pages(&mut self, buffer: BufferId, pages: ReadPages) {
        if let Some(large) = self.buffers.get_mut(&buffer) {
            pin(&large.access, pages);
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

/// Stores `pages` and makes them the pinned pages of the buffer.
fn pin(access: &LargeAccess, pages: ReadPages) {
    for (number, open) in access.files.iter() {
        if *number != pages.file {
            // The windows show the text of one file.
            open.pages.pin([]);
        }
    }
    let Some(open) = access.files.get(&pages.file) else {
        return;
    };
    let numbers: Vec<PageNumber> = pages.pages.iter().map(|(page, _)| *page).collect();
    // The pin comes first, so no new page pushes out another one of the set.
    open.pages.pin(numbers);
    for (page, bytes) in pages.pages {
        open.pages.insert(page, bytes);
    }
}
