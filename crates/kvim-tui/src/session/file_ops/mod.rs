//! The file operations of the session: the one operation that runs, the
//! operations that wait for it, and the result that the worker returns.
//!
//! A file command builds one request and puts it in the outbox. The event loop
//! hands it to the worker and returns the typed result here. `save.rs`,
//! `reload.rs`, and `open.rs` hold the commands. See `docs/files.md`.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use kvim_core::BufferRevision;
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, FilePath, FileRequest, FileResult, Overwrite, ReloadOutcome, SaveIntent, WriteNotice,
};

use crate::language::{AfterSave, OwnSave, PendingPosition};
use crate::session::close::LastBuffer;
use crate::session::file_ops::open::FileReach;
use crate::session::file_ops::reload::{PendingReload, ReloadOrigin};
use crate::session::file_ops::save::{FormatBeforeSave, SaveAllRun, SaveGoal, SaveStep};
use crate::session::messages::MessageLevel;
use crate::session::messages::failure_text;
use crate::session::types::{FileRequestFailure, Redraw, file_name_of};
use crate::session::waiting::{SaveWait, UnconfirmedWrite};
use crate::session::{RunEnd, Session, UnsavedChanges, tree_change};
use crate::source_change_emphasis::{SourceChangeEmphasis, SourceChangeEmphasisRefusal};
use crate::source_presentation::{SourcePresentation, SourcePresentationRefusal};
use crate::tree::TreeChange;

/// The state of the file operations of one session.
#[derive(Debug, Default)]
pub(super) struct FileOps {
    /// The file operation that waits for the bounded worker service.
    pub(in crate::session) outbox: Option<FileRequest>,
    /// The file operation that the editor waits for.
    pub(in crate::session) pending: Option<PendingFile>,
    /// The user file operations that wait for the running one.
    ///
    /// A value exists only while something blocks it, because every end of a
    /// file operation and of a format calls [`Session::start_waiting`].
    pub(in crate::session) waiting: Waiting,
    /// Reports whether a workspace change still needs its reload check.
    ///
    /// The editor runs one file operation at a time, so a burst that arrives
    /// during a save waits for that save instead of displacing it.
    pub(in crate::session) reload_due: bool,
    /// The buffers whose unsaved changes `:q!` discarded and whose files the
    /// editor still has to read, each with the revision that the user discarded.
    /// The list holds one entry for each loaded buffer at most.
    pub(in crate::session) discards: BTreeMap<BufferId, BufferRevision>,
    /// The file that the running open or reload names.
    pub(in crate::session) subject: String,
    /// The saves without a confirmed outcome when the editor ended.
    pub(in crate::session) unconfirmed: Vec<UnconfirmedWrite>,
    /// The paths that the editor opens.
    pub(in crate::session) reach: FileReach,
}

/// The file operation that the editor waits for.
///
/// The editor runs one file operation at a time, so a second request cannot
/// apply an obsolete result over a newer buffer state.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum PendingFile {
    /// One change of the file tree runs. It is a file operation too, so no save
    /// runs beside it.
    TreeChange {
        kind: tree_change::ChangeKind,
        /// The name of the first entry that the change acts on.
        name: String,
        /// The first named entry, as the report of the editor's end names it.
        path: PathBuf,
        /// What the worker tells an editor that ended before the result.
        notice: WriteNotice,
        /// Whether input still waits for the change.
        wait: SaveWait,
    },
    /// One ordinary file is loading.
    Open {
        /// The editor window that asked, which shows the file.
        window: WindowId,
        /// The cursor target inside the file, for a jump. A failed open drops
        /// it together with the request.
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup file is loading beside its construction scratch.
    InitialOpen {
        scratch: BufferId,
        revision: BufferRevision,
    },
    /// One file is loading for atomic source-change emphasis.
    SourceChangeOpen {
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One loaded clean file is refreshing for atomic source-change emphasis.
    SourceChangeReload {
        target: PendingReload,
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One file is loading for an atomic source presentation.
    SourcePresentation(SourcePresentation),
    /// One buffer is saving.
    Save {
        /// The buffer that the save belongs to.
        buffer: BufferId,
        /// The step that follows the save.
        then: AfterSave,
        /// The format state that the save report names.
        format: FormatBeforeSave,
        /// The write of every modified buffer that this save belongs to.
        run: Option<SaveAllRun>,
        /// What the save writes.
        goal: SaveGoal,
        /// Whether the step after the save still follows it.
        wait: SaveWait,
        /// What the worker reports about the write.
        notice: WriteNotice,
        /// The buffer revision that the write holds.
        revision: BufferRevision,
    },
    /// Loaded buffers are checked against their files.
    Reload {
        /// The buffers that the result may replace, bounded by the buffer list.
        targets: Vec<PendingReload>,
        /// Who asked for the check.
        origin: ReloadOrigin,
    },
}

/// The most writes that can wait when one more closing save arrives.
///
/// The bound follows from the structure: one write of a plain command, and one
/// write of a closing save that `Ctrl-C` released. A further closing save is
/// refused. A write of every modified buffer keeps the writes to a named path,
/// of which these two sources make at most two.
pub(super) const WAITING_WRITES_MAX: usize = 2;

/// The file operations of the user that wait for the running file operation.
///
/// A closing save also waits for the format of an earlier save. The writes run
/// first, in their order, and then the one operation that input waits for.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Waiting {
    /// The writes that input does not wait for, unless one of them quits.
    pub(in crate::session) writes: VecDeque<WaitingWrite>,
    /// The operation that input waits for.
    pub(in crate::session) blocking: Option<BlockingFile>,
}

impl Waiting {
    /// Reports whether the editor quits after one of the writes.
    pub(in crate::session) fn write_quits(&self) -> bool {
        self.writes.iter().any(WaitingWrite::quits)
    }
}

/// One write that waits and that input does not wait for.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum WaitingWrite {
    /// The save of one buffer, which keeps its window.
    Buffer {
        buffer: BufferId,
        step: SaveStep,
        run: Option<SaveAllRun>,
    },
    /// The write of every modified buffer.
    All { intent: SaveIntent, end: RunEnd },
}

impl WaitingWrite {
    /// Reports whether the editor quits after this write.
    pub(super) fn quits(&self) -> bool {
        matches!(
            self,
            Self::All {
                end: RunEnd::Quit,
                ..
            } | Self::Buffer {
                run: Some(SaveAllRun {
                    end: RunEnd::Quit,
                    ..
                }),
                ..
            }
        )
    }
}

/// One operation that waits for a file operation or a save, and that input
/// waits for (D-017).
#[derive(Debug, Eq, PartialEq)]
pub(super) enum BlockingFile {
    /// One file opens.
    Open { path: FilePath, target: OpenTarget },
    /// One buffer reads its file again.
    Reload {
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// One window closes, as `:q`, `:q!`, and the window close key ask.
    CloseWindow {
        region: WindowId,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// The editor ends, as `:qa` and `:qa!` ask.
    QuitAll { unsaved: UnsavedChanges },
    /// One buffer leaves the buffer list.
    RemoveBuffer { buffer: BufferId, last: LastBuffer },
    /// One change of the file tree.
    TreeChange {
        change: TreeChange,
        overwrite: Overwrite,
    },
    /// One save that closes a window after it completes.
    CloseSave {
        buffer: BufferId,
        window: WindowId,
        step: SaveStep,
    },
}

/// Where the file of one ordinary open goes.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum OpenTarget {
    /// The window that asked, with the cursor target of a jump.
    Window {
        window: WindowId,
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup, which replaces its unchanged scratch buffer.
    Startup {
        scratch: BufferId,
        revision: BufferRevision,
    },
}

impl Session {
    /// Takes the file request that the event loop must submit.
    ///
    /// The session never runs the request itself, so the event loop stays free
    /// from filesystem work.
    pub fn take_file_request(&mut self) -> Option<FileRequest> {
        self.files.outbox.take()
    }

    /// Applies one completed file operation as one state transition.
    #[must_use]
    pub fn apply_file_result(&mut self, result: FileResult) -> Redraw {
        let mut redraw = self.publish_file_result(result);
        // The operations of the user run before every background operation.
        redraw = self.start_waiting().or(redraw);
        self.start_discards();
        if self.files.reload_due {
            self.start_watch_reload();
        }
        redraw.or(self.reconcile_recovery_question())
    }

    /// Publishes one completed file operation.
    fn publish_file_result(&mut self, result: FileResult) -> Redraw {
        let pending = self.files.pending.take();
        match result {
            FileResult::Opened { requested, outcome } => match (pending, outcome) {
                (
                    Some(PendingFile::SourceChangeOpen {
                        emphasis,
                        generation,
                    }),
                    Ok(file),
                ) => {
                    if !self.source.change_generation.is_current(generation) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::Obsolete));
                        return Redraw::Skipped;
                    }
                    if !emphasis.fits(file.text.line_count()) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::RangeOutsideBuffer));
                        return Redraw::Skipped;
                    }
                    let requested_path = self.root.as_path().join(emphasis.path().as_path());
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    if self.active_buffer().path() != Some(requested_path.as_path()) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    self.install_source_change_emphasis(emphasis);
                    self.source.change_result = Some(Ok(()));
                    redraw.or(Redraw::Needed)
                }
                (Some(PendingFile::SourceChangeOpen { .. }), Err(_)) => {
                    self.source.change_result = Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                    Redraw::Skipped
                }
                (Some(PendingFile::SourcePresentation(presentation)), Ok(file)) => {
                    if !presentation.fits(file.text.line_count()) {
                        self.source.presentation_result =
                            Some(Err(SourcePresentationRefusal::RangeOutsideBuffer));
                        return Redraw::Skipped;
                    }
                    let requested_path = self.root.as_path().join(presentation.path().as_path());
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    if self.active_buffer().path() != Some(requested_path.as_path()) {
                        self.source.presentation_result =
                            Some(Err(SourcePresentationRefusal::OpenFailed));
                        return redraw;
                    }
                    self.install_source_presentation(presentation);
                    self.source.presentation_result = Some(Ok(()));
                    redraw.or(Redraw::Needed)
                }
                (Some(PendingFile::SourcePresentation(_)), Err(_)) => {
                    self.source.presentation_result =
                        Some(Err(SourcePresentationRefusal::OpenFailed));
                    Redraw::Skipped
                }
                (Some(PendingFile::InitialOpen { scratch, revision }), Ok(file)) => {
                    let target = file.target.clone();
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    let Some(loaded) = self.buffers.find_target(&target) else {
                        return redraw;
                    };
                    redraw.or(self.remove_initial_scratch(scratch, revision, loaded))
                }
                (
                    Some(PendingFile::Open {
                        window, position, ..
                    }),
                    Ok(file),
                ) => self.publish_open(file, window, position),
                (_, Ok(file)) => {
                    let window = self.windows.focused_window();
                    self.publish_open(file, window, None)
                }
                (pending, Err(error)) => {
                    let requested = match pending {
                        Some(PendingFile::Open {
                            typed: Some(typed), ..
                        }) => typed,
                        _ => requested.absolute(&self.root),
                    };
                    self.set_message(
                        failure_text("open", error, &self.shown_path(&requested)),
                        MessageLevel::Error,
                    );
                    Redraw::Needed
                }
            },
            FileResult::FormatFirst { buffer, target } => {
                self.format_before_path_save(buffer, target, pending)
            }
            FileResult::Saved {
                buffer,
                requested,
                target,
                outcome,
            } => {
                let (then, format, run, goal) = match pending {
                    Some(PendingFile::Save {
                        then,
                        format,
                        run,
                        goal,
                        ..
                    }) => (then, format, run, goal),
                    Some(
                        PendingFile::TreeChange { .. }
                        | PendingFile::Open { .. }
                        | PendingFile::InitialOpen { .. }
                        | PendingFile::SourceChangeOpen { .. }
                        | PendingFile::SourceChangeReload { .. }
                        | PendingFile::SourcePresentation(_)
                        | PendingFile::Reload { .. },
                    )
                    | None => (
                        AfterSave::Stay,
                        FormatBeforeSave::Silent,
                        None,
                        SaveGoal::Own(SaveIntent::Checked),
                    ),
                };
                self.publish_save(
                    buffer,
                    (&requested, target.as_ref()),
                    outcome,
                    then,
                    format,
                    run,
                    goal,
                )
            }
            FileResult::Reloaded { buffers } => {
                if let Some(PendingFile::SourceChangeReload {
                    target,
                    emphasis,
                    generation,
                }) = pending
                {
                    if !self.source.change_generation.is_current(generation) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::Obsolete));
                        return Redraw::Skipped;
                    }
                    let reload_succeeded = buffers.iter().any(|result| {
                        result.buffer == target.buffer
                            && matches!(
                                result.outcome,
                                Ok(ReloadOutcome::Unchanged | ReloadOutcome::Loaded(_))
                            )
                    });
                    let redraw = self.publish_reload(
                        buffers,
                        std::slice::from_ref(&target),
                        ReloadOrigin::SourceChange,
                    );
                    if !reload_succeeded {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    let requested = self.root.as_path().join(emphasis.path().as_path());
                    if self.active_buffer().path() != Some(requested.as_path()) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    if !emphasis.fits(self.active_buffer().text().line_count()) {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::RangeOutsideBuffer));
                        return redraw;
                    }
                    self.install_source_change_emphasis(emphasis);
                    self.source.change_result = Some(Ok(()));
                    return redraw.or(Redraw::Needed);
                }
                let Some(PendingFile::Reload {
                    targets, origin, ..
                }) = pending
                else {
                    // A newer request displaced this check, so its outcome
                    // describes buffer states that the editor already left.
                    return Redraw::Skipped;
                };
                let redraw = self.publish_reload(buffers, &targets, origin);
                if origin == ReloadOrigin::Discard {
                    self.finish_discards(&targets);
                }
                redraw
            }
        }
    }

    /// Reports that one file request produced no result.
    ///
    /// The buffer keeps every unsaved change, so the user can repeat the
    /// operation.
    #[must_use]
    pub fn abandon_file_request(&mut self, failure: FileRequestFailure) -> Redraw {
        let pending = self.files.pending.take();
        let slot = self.reduction.write_slot.take();
        self.release_slot(slot);
        self.files.outbox = None;
        let background = matches!(
            &pending,
            Some(PendingFile::Reload {
                origin: ReloadOrigin::Watch,
                ..
            })
        );
        match pending {
            Some(PendingFile::SourceChangeOpen { .. })
            | Some(PendingFile::SourceChangeReload { .. }) => {
                self.source.change_result = Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
            }
            Some(PendingFile::Reload {
                ref targets,
                origin: ReloadOrigin::Discard,
                ..
            }) => self.finish_discards(targets),
            _ => {}
        }
        // A write of every modified buffer goes on past a write that could not
        // start, as past a write that failed. A cancellation ends the editor.
        let continued = match &pending {
            Some(PendingFile::Save {
                buffer,
                run: Some(run),
                ..
            }) if failure != FileRequestFailure::Cancelled => {
                let name = self
                    .buffers
                    .get(*buffer)
                    .map_or_else(String::new, |file| file.name().to_owned());
                let text = failure_text("save", failure.message(), &name);
                Some(self.fail_save(text, Some(run.clone())))
            }
            _ => None,
        };
        // The operations of the user run before every background operation.
        let saved = self.start_waiting();
        self.start_discards();
        if self.files.reload_due {
            self.start_watch_reload();
        }
        if background {
            // The user asked for no background check, so its failure reports
            // nothing. The next burst asks again.
            return saved;
        }
        if let Some(redraw) = continued {
            return redraw;
        }
        self.set_message(failure.message(), MessageLevel::Error);
        Redraw::Needed
    }

    /// Queues one file request. The caller checked that no other one runs.
    pub(in crate::session) fn start_file_request(
        &mut self,
        request: FileRequest,
        pending: PendingFile,
    ) -> Redraw {
        self.queue_file_request(request, pending);
        Redraw::Needed
    }

    /// Reports that a second operation cannot wait behind the running one.
    pub(in crate::session) fn refuse_running_file_operation(&mut self) -> Redraw {
        self.set_message(FILE_OPERATION_RUNNING_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports whether a closing save must wait.
    ///
    /// It waits for the running file operation, and also for the format of an
    /// earlier save, because one format runs at a time.
    pub(in crate::session) fn closing_save_blocked(&self) -> bool {
        self.files.pending.is_some() || self.save_behind_format().is_some()
    }

    /// Reports whether a write already waits.
    pub(in crate::session) fn write_waits(&self) -> bool {
        !self.files.waiting.writes.is_empty()
    }

    /// Holds one write until the running file operation ends.
    ///
    /// A write of every modified buffer covers each waiting write of an own
    /// file, so it replaces those. A write to a named path stays. The callers
    /// refuse a second plain write of one buffer.
    pub(in crate::session) fn wait_write(&mut self, write: WaitingWrite) -> Redraw {
        if matches!(write, WaitingWrite::All { .. }) {
            self.files.waiting.writes.retain(|waiting| {
                matches!(
                    waiting,
                    WaitingWrite::Buffer {
                        step: SaveStep::Write(_, SaveGoal::Path { .. }),
                        ..
                    }
                )
            });
        }
        self.files.waiting.writes.push_back(write);
        Redraw::Skipped
    }

    /// Holds one operation until nothing blocks it.
    ///
    /// Input waits while it waits, so only an open that no key asks for, such
    /// as a late definition answer, can find another one. It is refused.
    pub(in crate::session) fn wait_blocking(&mut self, operation: BlockingFile) -> Redraw {
        // `Ctrl-C` keeps the write of a closing save, so the writes need room.
        let no_room = matches!(operation, BlockingFile::CloseSave { .. })
            && self.files.waiting.writes.len() >= WAITING_WRITES_MAX;
        if self.files.waiting.blocking.is_some() || no_room {
            return self.refuse_running_file_operation();
        }
        self.files.waiting.blocking = Some(operation);
        Redraw::Skipped
    }

    /// Starts the waiting operations once nothing blocks them.
    ///
    /// The write of every modified buffer queues its next save before this
    /// call, so it finishes completely first.
    pub(in crate::session) fn start_waiting(&mut self) -> Redraw {
        let needs_format_slot = match self.files.waiting.writes.front() {
            Some(WaitingWrite::Buffer {
                step: SaveStep::Format(_),
                ..
            }) => true,
            Some(_) => false,
            None => matches!(
                self.files.waiting.blocking,
                Some(BlockingFile::CloseSave { .. } | BlockingFile::TreeChange { .. })
            ),
        };
        // A save that asks about a changed file is not finished.
        if self.asks_about_result()
            || self.files.pending.is_some()
            || (needs_format_slot && self.closing_save_blocked())
        {
            return Redraw::Skipped;
        }
        if let Some(write) = self.files.waiting.writes.pop_front() {
            let redraw = self.start_write(write);
            // A refused write runs nothing, so the next step follows now. Each
            // call takes one step out of the queue, which bounds the depth.
            return self.start_waiting().or(redraw);
        }
        match self.files.waiting.blocking.take() {
            Some(operation) => self.start_blocking(operation),
            None => Redraw::Skipped,
        }
    }

    /// Starts one write that waited.
    fn start_write(&mut self, write: WaitingWrite) -> Redraw {
        match write {
            WaitingWrite::Buffer { buffer, step, run } => match step {
                SaveStep::Write(format, goal) => {
                    self.start_buffer_save(buffer, AfterSave::Stay, format, run, goal)
                }
                SaveStep::Format(intent) => self.start_own_save(
                    buffer,
                    OwnSave {
                        then: AfterSave::Stay,
                        intent,
                    },
                ),
            },
            WaitingWrite::All { intent, end } => self.save_all_buffers(intent, end),
        }
    }

    /// Starts one operation that waited, over the target that exists now.
    fn start_blocking(&mut self, operation: BlockingFile) -> Redraw {
        match operation {
            BlockingFile::Open { path, target } => self.start_open(path, target),
            // A plain reload of a buffer that is still modified asks.
            BlockingFile::Reload { buffer, unsaved } => match self.buffers.get(buffer) {
                None => Redraw::Skipped,
                Some(_) => self.reload_named(buffer, unsaved),
            },
            BlockingFile::CloseWindow {
                region,
                buffer,
                unsaved,
            } => self.close_named_window(region, buffer, unsaved),
            BlockingFile::QuitAll { unsaved } => self.quit_all(unsaved),
            BlockingFile::RemoveBuffer { buffer, last } => self.remove_named_buffer(buffer, last),
            BlockingFile::TreeChange { change, overwrite } => {
                self.queue_tree_mutation(change, overwrite)
            }
            BlockingFile::CloseSave {
                buffer,
                window,
                step,
            } => {
                let then = AfterSave::CloseWindow(window);
                match step {
                    SaveStep::Format(intent) => {
                        self.start_own_save(buffer, OwnSave { then, intent })
                    }
                    SaveStep::Write(format, goal) => {
                        self.start_buffer_save(buffer, then, format, None, goal)
                    }
                }
            }
        }
    }

    /// Puts one file request in the outbox for the event loop.
    pub(in crate::session) fn queue_file_request(
        &mut self,
        request: FileRequest,
        pending: PendingFile,
    ) {
        debug_assert!(
            self.files.pending.is_none(),
            "the editor runs one file operation at a time"
        );
        debug_assert!(
            self.files.outbox.is_none(),
            "the event loop takes the queued request before the next command runs"
        );
        self.files.subject = match &request {
            FileRequest::Open(open) => file_name_of(open.path.as_path()),
            FileRequest::Reload(reload) => reload
                .targets
                .first()
                .map_or_else(String::new, |first| file_name_of(first.target.as_path())),
            FileRequest::Save(_) | FileRequest::SaveAs(_) => String::new(),
        };
        self.files.outbox = Some(request);
        self.files.pending = Some(pending);
    }
}

/// The refusal of an operation that cannot wait behind the running one.
pub(super) const FILE_OPERATION_RUNNING_NOTE: &str = "one file operation is already running";
pub(in crate::session) mod open;
pub(in crate::session) mod reload;
pub(in crate::session) mod save;
