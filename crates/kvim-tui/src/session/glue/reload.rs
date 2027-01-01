//! The `impl Session` part of reload (D-039).
//!
//! The functions of this file need the coordinator: the buffers, the windows,
//! the editing state, the language state, or the recovery lanes next to the
//! file state. The types live in `file_ops/reload.rs`.

use std::path::Path;

use kvim_core::TextBuffer;
use kvim_editor::ColumnLimit;
use kvim_language::WholeTextService;
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, ExternalChange, FileBuffer, FileIdentity, FileRequest, MergedChange, OpenError,
    OpenedFile, OutsideChange, ReloadOutcome, ReloadRequest, ReloadTarget, ReloadTrigger,
    ReloadedBuffer,
};

use crate::session::Session;
use crate::session::analysis::BufferAnalysis;
use crate::session::close::UnsavedChanges;
use crate::session::confirm::ConfirmedAction;
use crate::session::file_ops::reload::{PendingReload, ReloadOrigin, UnsavedText};
use crate::session::file_ops::save::NO_FILE_NAME_NOTE;
use crate::session::file_ops::{BlockingFile, PendingFile};
use crate::session::messages::MessageLevel;
use crate::session::messages::{failure_text, file_counts};
use crate::session::pointer::PointerDragState;
use crate::session::types::Redraw;

impl Session {
    /// Reads the file of the focused window again.
    ///
    /// `:e` reaches this entry point with [`UnsavedChanges::Protect`], and `:e!`
    /// with [`UnsavedChanges::Discard`]. A buffer that holds unsaved changes
    /// asks first, because the buffer text is then the only copy of that work.
    /// See `docs/files.md`.
    pub(in crate::session) fn reload_active(&mut self, unsaved: UnsavedChanges) -> Redraw {
        self.reload_named(self.active(), unsaved)
    }

    /// Reads the file of one buffer again, and asks before it loses work.
    pub(in crate::session) fn reload_named(
        &mut self,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    ) -> Redraw {
        // The reload and its question see the state after the save.
        if self.save_pending(Some(buffer)) {
            return self.wait_blocking(BlockingFile::Reload { buffer, unsaved });
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        if file.path().is_none() {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return Redraw::Needed;
        }
        if unsaved == UnsavedChanges::Discard {
            return self.reload_buffer(buffer, UnsavedText::Discard);
        }
        if !file.is_modified() {
            return self.reload_buffer(buffer, UnsavedText::Keep);
        }
        // The question names the buffer, so the user reads which file the
        // reload replaces before the answer.
        let question = format!("Reload {} and discard the unsaved changes", file.name());
        self.ask_confirmation(question, ConfirmedAction::DiscardOnReload { buffer })
    }

    /// Reads the file of one named buffer again.
    ///
    /// The caller names the buffer, so a confirmed reload reads the file of the
    /// buffer that its question named. An open that completes while the
    /// question waits makes another buffer active, and that buffer keeps its
    /// own text. See `docs/files.md`.
    pub(in crate::session) fn reload_buffer(
        &mut self,
        buffer: BufferId,
        unsaved: UnsavedText,
    ) -> Redraw {
        let Some(file) = self.buffers.get(buffer) else {
            // Only an unload removes a buffer, and no key reaches the editor
            // while a question waits, so the buffer is always loaded here.
            debug_assert!(
                false,
                "the buffer list holds every buffer that a question named"
            );
            return Redraw::Skipped;
        };
        let Some(target) = file.target().cloned() else {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return Redraw::Needed;
        };
        let revision = file.text().revision();
        if self.files.activity.is_busy() {
            let unsaved = match unsaved {
                UnsavedText::Keep => UnsavedChanges::Protect,
                UnsavedText::Discard => UnsavedChanges::Discard,
            };
            return self.wait_blocking(BlockingFile::Reload { buffer, unsaved });
        }
        self.start_file_request(
            FileRequest::Reload(ReloadRequest {
                targets: vec![ReloadTarget {
                    buffer,
                    target: target.clone(),
                    trigger: ReloadTrigger::Read,
                }],
                files: self.env.settings.files,
                state_directory: self.recovery.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: vec![PendingReload {
                    buffer,
                    target,
                    revision,
                    unsaved,
                }],
                origin: ReloadOrigin::Command,
            },
        )
    }

    /// Checks every loaded buffer against its file after a workspace change.
    ///
    /// The burst names no buffer: a content change carries no path, and a lost
    /// event leaves the named directories incomplete. The check therefore
    /// covers every loaded buffer, which the buffer list bounds. A buffer that
    /// holds unsaved changes is compared and never read, so no reload can
    /// replace work that no file holds.
    pub(in crate::session) fn start_watch_reload(&mut self) {
        if self.files.activity.is_busy() {
            // The editor runs one file operation at a time, so the check
            // follows the operation that already runs.
            self.files.reload_due = true;
            return;
        }
        self.files.reload_due = false;
        let ids = self.buffers.ids();
        let mut targets = Vec::new();
        let mut pending = Vec::new();
        for id in ids {
            let Some(file) = self.buffers.get(id) else {
                debug_assert!(false, "the list answers for every identity that it named");
                continue;
            };
            let Some(target) = file.target().cloned() else {
                // A buffer without a file name has no file to compare.
                continue;
            };
            let identity = file.identity();
            // A large file follows its file by the page checksums and the
            // growth rule, and not by a read of the whole file.
            let large = self.large_reload_trigger(id, file);
            if file.text().is_large() && large.is_none() {
                continue;
            }
            // A buffer above the threshold has no merge, so a change under
            // unsaved lines is compared and asked about at `:w` (D-009).
            let merges = file.is_modified()
                && self
                    .whole_text_refusal(file.text(), WholeTextService::Merge)
                    .is_none();
            targets.push(ReloadTarget {
                buffer: id,
                target: target.clone(),
                trigger: if let Some(large) = large {
                    large
                } else if let Some(base) = file.base().filter(|_| merges) {
                    ReloadTrigger::Merge {
                        recorded: identity,
                        base: base.snapshot(),
                        text: file.text().snapshot(),
                    }
                } else if file.is_modified() {
                    ReloadTrigger::Compare(identity)
                } else {
                    ReloadTrigger::Refresh {
                        recorded: identity,
                        text: file.text().snapshot(),
                    }
                },
            });
            pending.push(PendingReload {
                buffer: id,
                target,
                revision: file.text().revision(),
                unsaved: UnsavedText::Keep,
            });
        }
        if targets.is_empty() {
            return;
        }
        self.source.reports.checks_started();
        self.queue_file_request(
            FileRequest::Reload(ReloadRequest {
                targets,
                files: self.env.settings.files,
                state_directory: self.recovery.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: pending,
                origin: ReloadOrigin::Watch,
            },
        );
    }

    /// Publishes one completed reload check.
    ///
    /// Each outcome passes the publication gate of its own buffer, so a buffer
    /// that moved or changed while the check ran keeps its text. See
    /// `docs/files.md`.
    pub(in crate::session) fn publish_reload(
        &mut self,
        buffers: Vec<ReloadedBuffer>,
        targets: &[PendingReload],
        origin: ReloadOrigin,
    ) -> Redraw {
        let mut redraw = Redraw::Skipped;
        let mut obsolete = false;
        for result in buffers {
            let Some(target) = targets.iter().find(|target| target.buffer == result.buffer) else {
                debug_assert!(false, "the worker answers for the targets that it received");
                continue;
            };
            if !self.accepts_reload(target, &result) {
                obsolete = true;
                continue;
            }
            if origin == ReloadOrigin::Watch {
                self.settle_report(result.buffer, result.outcome.as_ref());
            }
            redraw = redraw.or(match result.outcome {
                // The buffer already holds what the file holds. A file that
                // changed during the read sends another burst.
                Ok(ReloadOutcome::Unchanged | ReloadOutcome::Unsettled) => Redraw::Skipped,
                Ok(ReloadOutcome::Loaded(file)) => self.publish_reloaded_text(target, file, origin),
                Ok(ReloadOutcome::Followed(change)) => {
                    self.publish_outside_change(result.buffer, change, origin)
                }
                Ok(ReloadOutcome::Merged(change)) => {
                    self.publish_merged_change(result.buffer, change, origin)
                }
                Ok(ReloadOutcome::Conflict) => {
                    self.report_external(result.buffer, ExternalChange::Changed, origin)
                }
                Ok(ReloadOutcome::Grown(identity)) => {
                    self.follow_large_growth(result.buffer, identity, origin)
                }
                Ok(ReloadOutcome::Untrusted) => self.distrust_large_file(result.buffer, origin),
                // The file holds nothing, so a discard leaves the buffer empty.
                Ok(ReloadOutcome::Missing) if origin == ReloadOrigin::Discard => {
                    self.discard_to_empty(result.buffer)
                }
                Ok(ReloadOutcome::Missing) => {
                    self.report_external(result.buffer, ExternalChange::Missing, origin)
                }
                Err(error) => {
                    self.report_reload_error(result.buffer, result.target.as_path(), &error, origin)
                }
            });
        }
        // The file may still differ from the buffer that left the check, so
        // one new check covers every obsolete outcome of this one. It starts
        // after the operations that the user waits for.
        if obsolete && origin == ReloadOrigin::Watch {
            self.files.reload_due = true;
        }
        redraw
    }

    /// Applies one outside change to a clean buffer as one undo step.
    ///
    /// The publication gate passed, so the difference starts from the text
    /// that the buffer holds. The language server and the syntax tree take it
    /// as an ordinary edit. See `docs/changes.md`.
    fn publish_outside_change(
        &mut self,
        buffer: BufferId,
        change: OutsideChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        let report = self.take_report(buffer);
        let Some(loaded) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        let before = loaded.text().snapshot();
        let (hunks, transaction) = change.difference.into_parts();
        if loaded
            .follow_file(transaction.clone(), &change.file, change.identity)
            .is_err()
        {
            debug_assert!(false, "the difference starts from the gated revision");
            return Redraw::Skipped;
        }
        let after = loaded.text().revision();
        if after == before.revision() {
            // Only the recorded file state changed.
            return Redraw::Needed;
        }
        self.advance_syntax(buffer, &before, after, transaction.as_ref());
        self.synchronize_language(buffer, &before, after, transaction.as_ref());
        self.move_findings(buffer, &before);
        self.move_incoming(buffer);
        if let Some(first) = hunks.first() {
            self.follow_change(buffer, first.new.start, origin == ReloadOrigin::Watch);
        }
        self.record_incoming(buffer, &hunks, before, report.as_ref());
        self.forget_source_presentation(buffer);
        self.text_changed(buffer, None);
        Redraw::Needed
    }

    /// Merges one outside change into a buffer with unsaved changes as one
    /// undo step.
    ///
    /// The publication gate passed, so the merge starts from the text that
    /// the buffer holds. The buffer keeps the lines of the user where both
    /// changed the same lines, and the message names the count. See
    /// `docs/changes.md` (D-020).
    fn publish_merged_change(
        &mut self,
        buffer: BufferId,
        change: MergedChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        let report = self.take_report(buffer);
        let Some(loaded) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        let before = loaded.text().snapshot();
        // A conflict shows the lines of the file, so it keeps a snapshot.
        let file = change.file.snapshot();
        if loaded
            .merge_file(&change.merge, change.file, change.identity)
            .is_err()
        {
            debug_assert!(false, "the merge starts from the gated revision");
            return Redraw::Skipped;
        }
        let after = loaded.text().revision();
        let name = loaded.name().to_owned();
        let conflicts = change.merge.conflicts().len();
        if after != before.revision() {
            let transaction = change.merge.transaction();
            self.advance_syntax(buffer, &before, after, transaction);
            self.synchronize_language(buffer, &before, after, transaction);
            self.move_findings(buffer, &before);
            self.move_incoming(buffer);
            if let Some(first) = change.merge.incoming().first() {
                self.follow_change(buffer, first.new.start, origin == ReloadOrigin::Watch);
            }
            self.record_incoming(buffer, change.merge.incoming(), before, report.as_ref());
            self.forget_source_presentation(buffer);
            self.text_changed(buffer, None);
        }
        self.record_conflicts(buffer, change.merge.conflicts(), file, report.as_ref());
        if conflicts > 0 {
            let lines = if conflicts == 1 { "change" } else { "changes" };
            self.set_message(
                format!("\"{name}\" changed on disk; {conflicts} {lines} kept your lines"),
                MessageLevel::Warning,
            );
        }
        Redraw::Needed
    }

    /// Reports whether one reload outcome still describes its buffer.
    ///
    /// A buffer that moved or changed while the check ran no longer describes
    /// the target and text that the worker checked.
    fn accepts_reload(&self, target: &PendingReload, result: &ReloadedBuffer) -> bool {
        if result.target != target.target {
            return false;
        }
        self.buffers.get(target.buffer).is_some_and(|file| {
            file.target() == Some(&target.target) && file.text().revision() == target.revision
        })
    }

    /// Replaces one buffer with the text that its file holds now.
    fn publish_reloaded_text(
        &mut self,
        target: &PendingReload,
        file: OpenedFile,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(loaded) = self.buffers.get(target.buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        if target.unsaved == UnsavedText::Keep && loaded.is_modified() {
            // The safety rule of this path: only the user decides to lose work,
            // and only `:e!` and `:q!` carry that decision. A modified buffer
            // receives the comparing trigger, which reads no text at all, and a
            // buffer that changed while the check ran fails the version gate
            // above.
            debug_assert!(false, "a comparing target never carries reloaded text");
            return Redraw::Skipped;
        }
        debug_assert!(
            loaded.target() == Some(&file.target),
            "a reload reads the path that its own buffer holds"
        );
        // The text reads another file now, also when both are large.
        self.forget_large_file(target.buffer);
        let redraw = self.replace_buffer_text(
            target.buffer,
            file.text,
            file.identity,
            target.unsaved,
            origin,
        );
        if let Some(large) = file.large {
            self.install_large_file(target.buffer, *large);
        }
        redraw
    }

    /// Replaces the text of one loaded buffer with its saved state.
    ///
    /// Every window that shows the buffer keeps its own cursor and its own
    /// first visible row, and both clamp to the new text, so a file that became
    /// shorter leaves no cursor beyond its end.
    pub(in crate::session) fn replace_buffer_text(
        &mut self,
        buffer: BufferId,
        text: TextBuffer,
        identity: Option<FileIdentity>,
        unsaved: UnsavedText,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(loaded) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        let (lines, bytes) = file_counts(&text);
        loaded.reload(text, identity);
        let name = loaded.name().to_owned();
        if unsaved == UnsavedText::Discard {
            self.queue_recovery_checkpoint(buffer);
        }
        // The reloaded buffer counts its versions from the start, so every
        // value that a buffer version guards must restart with it.
        self.language.mark_resync(buffer);
        self.language.forget_diagnostics(buffer);
        if let Some(entry) = self.analysis.buffers.get_mut(&buffer) {
            *entry = BufferAnalysis::default();
        }
        if self
            .analysis
            .pending
            .as_ref()
            .is_some_and(|target| target.analyzes(buffer))
        {
            self.analysis.pending = None;
        }
        self.forget_source_presentation(buffer);
        self.text_changed(buffer, None);
        if origin == ReloadOrigin::Command {
            self.set_message(
                format!("\"{name}\" {lines}L, {bytes}B reloaded"),
                MessageLevel::Info,
            );
        }
        Redraw::Needed
    }

    /// Ends the presentation that a new text outdates.
    fn forget_source_presentation(&mut self, buffer: BufferId) {
        let lines = self
            .buffers
            .get(buffer)
            .map_or(0, |file| file_counts(file.text()).0);
        let presentation_invalid = self
            .source
            .presentation
            .as_ref()
            .is_some_and(|presentation| {
                self.buffers
                    .get(buffer)
                    .and_then(FileBuffer::target)
                    .is_some_and(|target| target.relative_path() == Some(presentation.path()))
                    && !presentation.fits(lines)
            });
        if presentation_invalid {
            self.source.presentation = None;
        }
    }

    /// Brings every position that refers to one buffer back into its text.
    ///
    /// Every change of a buffer text calls this in the same step, so no frame
    /// and no input reads a position of the previous text. `owner` names the
    /// window whose view made the change, so the editor already placed its
    /// cursor. Every other window follows the changed lines.
    pub(in crate::session) fn text_changed(&mut self, buffer: BufferId, owner: Option<WindowId>) {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        let focused = self.windows.focused_window();
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) != Some(buffer) {
                continue;
            }
            // Only the focused window is in the active mode.
            let limit = if window == focused {
                self.editing.column_limit()
            } else {
                ColumnLimit::LastCharacter
            };
            let Some(state) = self.windows.state_mut(window) else {
                debug_assert!(false, "the identity list names leaves of the window tree");
                continue;
            };
            let moved = if owner == Some(window) {
                state.with_anchor_inside(text)
            } else {
                state.following(text, text.line_splices(), limit, &self.env.settings.display)
            };
            // A window whose lines are not resident keeps its positions. Its
            // next reconciliation moves them, when the pages arrived. A text
            // that replaced a longer one still needs each position inside it.
            *state = match (moved, text.line_index(text.line_count() - 1)) {
                (Ok(moved), _) => moved,
                (Err(_), Ok(last)) => state.clamped_to_line(last),
                (Err(_), Err(_)) => *state,
            };
        }
        // A waiting operator belongs to the text that its key named.
        if buffer == self.active() {
            self.resolver.abort_operator();
        }
        // The press named a character of the previous text, so the drag ends.
        if matches!(
            self.pointer.drag(),
            PointerDragState::Dragging { buffer: dragged, .. } if dragged == buffer
        ) {
            self.pointer.set_drag(PointerDragState::Idle);
        }
        self.reconcile_viewports(None);
    }

    /// Records what another program did to the file of one buffer.
    ///
    /// The buffer keeps its text and stays editable, because that text is the
    /// only copy that kvim can still write. The answer names whether the editor
    /// must report the state: a background check reports one state once, so a
    /// workspace that changes often never fills the message line.
    pub(super) fn mark_external(
        &mut self,
        buffer: BufferId,
        change: ExternalChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        let known = file.external_change() == Some(change);
        file.mark_external_change(change);
        if known && origin == ReloadOrigin::Watch {
            return Redraw::Skipped;
        }
        Redraw::Needed
    }

    /// Reports one external change that the editor cannot follow.
    pub(in crate::session) fn report_external(
        &mut self,
        buffer: BufferId,
        change: ExternalChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        if self.mark_external(buffer, change, origin) == Redraw::Skipped {
            return Redraw::Skipped;
        }
        let name = self
            .buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned());
        self.set_message(
            match change {
                ExternalChange::Changed => {
                    format!("{name} changed on disk; the buffer keeps its unsaved changes")
                }
                ExternalChange::Missing => {
                    format!("{name} is gone from disk; the buffer keeps the only copy")
                }
            },
            MessageLevel::Warning,
        );
        Redraw::Needed
    }

    /// Reports one file that changed but could not be read again.
    ///
    /// The buffer keeps its text, so a file that grew past the size limit, or
    /// that another program filled with bytes that are not text, still leaves
    /// the editor usable.
    fn report_reload_error(
        &mut self,
        buffer: BufferId,
        path: &Path,
        error: &OpenError,
        origin: ReloadOrigin,
    ) -> Redraw {
        if self.mark_external(buffer, ExternalChange::Changed, origin) == Redraw::Skipped {
            return Redraw::Skipped;
        }
        self.set_message(
            failure_text("reload", error, &self.shown_path(path)),
            MessageLevel::Error,
        );
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "reload_tests.rs"]
mod tests;
