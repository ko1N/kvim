//! The reloads of the session: the reload that the user asks for, the reload
//! after a change on the disk, and the text that replaces a buffer.
//!
//! See the section "Reload" of `docs/files.md`.

use std::path::Path;

use kvim_core::{BufferRevision, TextBuffer};
use kvim_editor::ColumnLimit;
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, ExternalChange, FileBuffer, FileIdentity, FileRequest, FileTarget, OpenError,
    OpenedFile, RELOAD_TARGETS_MAX, ReloadOutcome, ReloadRequest, ReloadTarget, ReloadTrigger,
    ReloadedBuffer,
};

use crate::session::Session;
use crate::session::analysis::BufferAnalysis;
use crate::session::close::UnsavedChanges;
use crate::session::confirm::ConfirmedAction;
use crate::session::file_ops::save::NO_FILE_NAME_NOTE;
use crate::session::file_ops::{BlockingFile, PendingFile};
use crate::session::messages::MessageLevel;
use crate::session::messages::{failure_text, file_counts};
use crate::session::pointer::PointerDragState;
use crate::session::types::Redraw;

/// Who asked for one reload check.
///
/// A check that the user typed reports its outcome. A background check reports
/// only an external change that the editor cannot follow, so a workspace that
/// changes often never fills the message line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum ReloadOrigin {
    /// A source-change request requires current on-disk text.
    SourceChange,
    /// The user typed `:e` or `:e!`.
    Command,
    /// `:q!` discards the changes of a buffer, so its file is read again.
    Discard,
    /// The workspace watcher reported a change.
    Watch,
}

/// Whether one queued reload may replace text that no file holds.
///
/// This is the safety rule of the reload path. Only `:e!` reaches
/// [`UnsavedText::Discard`], because only the user can decide to lose work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum UnsavedText {
    /// The reload must never replace it, so a modified buffer keeps its text.
    Keep,
    /// The user asked to discard it, which `:e!` does.
    Discard,
}

/// One buffer that waits for the outcome of a reload check.
///
/// The recorded target and version form the publication gate. A buffer that
/// moved or changed while the check ran makes the outcome obsolete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) struct PendingReload {
    /// The buffer that the outcome belongs to.
    pub(in crate::session) buffer: BufferId,
    /// The file target at the moment that the request left.
    pub(in crate::session) target: FileTarget,
    /// The buffer revision at the moment that the request left.
    pub(in crate::session) revision: BufferRevision,
    /// Whether the reload may replace unsaved text.
    pub(in crate::session) unsaved: UnsavedText,
}

impl Session {
    /// Reads the file of the focused window again.
    ///
    /// `:e` reaches this entry point with [`UnsavedChanges::Protect`], and `:e!`
    /// with [`UnsavedChanges::Discard`]. A buffer that holds unsaved changes
    /// asks first, because the buffer text is then the only copy of that work.
    /// See `docs/files.md`.
    pub(in crate::session) fn reload_active(&mut self, unsaved: UnsavedChanges) -> Redraw {
        self.reload_named(self.active, unsaved)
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
        if self.file_pending.is_some() {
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
                    bytes_max: file.text().bytes_max(),
                    trigger: ReloadTrigger::Read,
                }],
                files: self.settings.files,
                state_directory: self.state_directory.clone(),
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
        if self.file_pending.is_some() {
            // The editor runs one file operation at a time, so the check
            // follows the operation that already runs.
            self.reload_due = true;
            return;
        }
        self.reload_due = false;
        let ids = self.buffers.ids();
        debug_assert!(
            ids.len() <= RELOAD_TARGETS_MAX,
            "the buffer list bounds itself at BUFFERS_MAX entries"
        );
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
            targets.push(ReloadTarget {
                buffer: id,
                target: target.clone(),
                bytes_max: file.text().bytes_max(),
                trigger: if file.is_modified() {
                    ReloadTrigger::Compare(identity)
                } else {
                    ReloadTrigger::Refresh(identity)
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
        self.queue_file_request(
            FileRequest::Reload(ReloadRequest {
                targets,
                files: self.settings.files,
                state_directory: self.state_directory.clone(),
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
        for result in buffers {
            let Some(target) = targets.iter().find(|target| target.buffer == result.buffer) else {
                debug_assert!(false, "the worker answers for the targets that it received");
                continue;
            };
            if !self.accepts_reload(target, &result) {
                continue;
            }
            redraw = redraw.or(match result.outcome {
                // The buffer already holds what the file holds.
                Ok(ReloadOutcome::Unchanged) => Redraw::Skipped,
                Ok(ReloadOutcome::Loaded(file)) => self.publish_reloaded_text(target, file, origin),
                Ok(ReloadOutcome::Conflict) => {
                    self.report_external(result.buffer, ExternalChange::Changed, origin)
                }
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
        redraw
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
        self.replace_buffer_text(
            target.buffer,
            file.text,
            file.identity,
            target.unsaved,
            origin,
        )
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
        if let Some(entry) = self.analysis.get_mut(&buffer) {
            *entry = BufferAnalysis::default();
        }
        if self
            .analysis_pending
            .as_ref()
            .is_some_and(|target| target.analyzes(buffer))
        {
            self.analysis_pending = None;
        }
        if origin != ReloadOrigin::SourceChange {
            self.source_change_emphasis = None;
            self.source_change_generation.invalidate();
        }
        let presentation_invalid = self
            .source_presentation
            .as_ref()
            .is_some_and(|presentation| {
                self.buffers
                    .get(buffer)
                    .and_then(FileBuffer::target)
                    .is_some_and(|target| target.relative_path() == Some(presentation.path()))
                    && !presentation.fits(lines)
            });
        if presentation_invalid {
            self.source_presentation = None;
        }
        self.text_changed(buffer, None);
        if origin == ReloadOrigin::Command {
            self.set_message(
                format!("\"{name}\" {lines}L, {bytes}B reloaded"),
                MessageLevel::Info,
            );
        }
        Redraw::Needed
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
            *state = if owner == Some(window) {
                state.with_anchor_inside(text)
            } else {
                state.following(text, text.line_splices(), limit, &self.settings.display)
            };
        }
        // A waiting operator belongs to the text that its key named.
        if buffer == self.active {
            self.resolver.abort_operator();
        }
        // The press named a character of the previous text, so the drag ends.
        if matches!(
            self.pointer_drag,
            PointerDragState::Dragging { buffer: dragged, .. } if dragged == buffer
        ) {
            self.pointer_drag = PointerDragState::Idle;
        }
        self.reconcile_viewports(None);
    }

    /// Records what another program did to the file of one buffer.
    ///
    /// The buffer keeps its text and stays editable, because that text is the
    /// only copy that kvim can still write. The answer names whether the editor
    /// must report the state: a background check reports one state once, so a
    /// workspace that changes often never fills the message line.
    fn mark_external(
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
