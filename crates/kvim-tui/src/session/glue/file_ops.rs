//! The `impl Session` part of the file operations (D-039).
//!
//! The host entry points, the delegates that other files call, and the
//! fan-out of one completed file operation. The queue, the waiting writes, and
//! the one running operation live in [`FileOps`](super::super::file_ops::FileOps).

use std::slice;

use kvim_workspace::{FileRequest, FileResult, ReloadOutcome, SaveIntent};

use super::super::Session;
use super::super::file_ops::reload::ReloadOrigin;
use super::super::file_ops::save::{FormatBeforeSave, SaveGoal, SaveStep};
use super::super::file_ops::{
    BlockingFile, FILE_OPERATION_RUNNING_NOTE, NextWaiting, PendingFile, WaitingWrite,
};
use super::super::messages::{MessageLevel, failure_text};
use super::super::types::{FileRequestFailure, Redraw};
use crate::language::{AfterSave, OwnSave};
use crate::source_change_emphasis::SourceChangeEmphasisRefusal;
use crate::source_presentation::SourcePresentationRefusal;

impl Session {
    /// Takes the file request that the event loop must submit.
    ///
    /// The session never runs the request itself, so the event loop stays free
    /// from filesystem work.
    pub fn take_file_request(&mut self) -> Option<FileRequest> {
        self.files.take_request()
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
        let redraw = redraw.or(self.reconcile_recovery_question());
        self.advance_follow().or(redraw)
    }

    /// Publishes one completed file operation.
    fn publish_file_result(&mut self, result: FileResult) -> Redraw {
        let pending = self.files.activity.take_pending();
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
                    let requested_path = self.env.root.as_path().join(emphasis.path().as_path());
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
                    let requested_path =
                        self.env.root.as_path().join(presentation.path().as_path());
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
                        _ => requested.absolute(&self.env.root),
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
                                Ok(ReloadOutcome::Unchanged
                                    | ReloadOutcome::Loaded(_)
                                    | ReloadOutcome::Followed(_))
                            )
                    });
                    let redraw = self.publish_reload(
                        buffers,
                        slice::from_ref(&target),
                        ReloadOrigin::SourceChange,
                    );
                    if !reload_succeeded {
                        self.source.change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    let requested = self.env.root.as_path().join(emphasis.path().as_path());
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
        let (pending, slot) = self.files.abandon();
        self.release_slot(slot);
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
        self.files.activity.is_busy() || self.save_behind_format().is_some()
    }

    /// Reports whether a write already waits.
    pub(in crate::session) fn write_waits(&self) -> bool {
        self.files.write_waits()
    }

    /// Holds one write until the running file operation ends.
    ///
    /// A write of every modified buffer covers each waiting write of an own
    /// file, so it replaces those. A write to a named path stays. The callers
    /// refuse a second plain write of one buffer.
    pub(in crate::session) fn wait_write(&mut self, write: WaitingWrite) -> Redraw {
        self.files.wait_write(write);
        Redraw::Skipped
    }

    /// Holds one operation until nothing blocks it.
    ///
    /// Input waits while it waits, so only an open that no key asks for, such
    /// as a late definition answer, can find another one. It is refused.
    pub(in crate::session) fn wait_blocking(&mut self, operation: BlockingFile) -> Redraw {
        if self.files.wait_blocking(operation) {
            Redraw::Skipped
        } else {
            self.refuse_running_file_operation()
        }
    }

    /// Starts the waiting operations once nothing blocks them.
    ///
    /// The write of every modified buffer queues its next save before this
    /// call, so it finishes completely first.
    pub(in crate::session) fn start_waiting(&mut self) -> Redraw {
        let asks = self.asks_about_result();
        let format_runs = self.save_behind_format().is_some();
        match self.files.next_waiting(asks, format_runs) {
            NextWaiting::Nothing => Redraw::Skipped,
            NextWaiting::Write(write) => {
                let redraw = self.start_write(write);
                // A refused write runs nothing, so the next step follows now.
                // Each call takes one step out of the queue, which bounds the
                // depth.
                self.start_waiting().or(redraw)
            }
            NextWaiting::Blocking(operation) => self.start_blocking(operation),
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
        self.files.queue(request, pending);
    }
}
