//! The close of a window, the quit of the editor, and the unload of a buffer.
//!
//! Each of them protects the unsaved changes of every buffer (D-003, D-008).
//! See `docs/windows.md` and `docs/files.md`.

use std::collections::BTreeSet;
use std::mem;

use kvim_core::TextBuffer;
use kvim_input::{Command, Mode};
use kvim_ui::{CloseOutcome, WindowId};
use kvim_workspace::{
    BufferId, FileBuffer, FileRequest, ReloadRequest, ReloadTarget, ReloadTrigger,
};

use super::Session;
use super::file_ops::reload::{PendingReload, ReloadOrigin, UnsavedText};
use super::file_ops::{BlockingFile, PendingFile};
use super::messages::MessageLevel;
use super::types::{Redraw, RunState};
use crate::embed::InputRequest;
use crate::language::LanguageRequest;
use crate::window::WindowOutcome;

/// Whether one typed command protects unsaved changes or discards them.
///
/// `:q` and `:qa` refuse, `:e` asks, and `:q!`, `:qa!`, and `:e!` discard at
/// once, because only the user can decide to lose work. See `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsavedChanges {
    /// Keep the unsaved changes: a quit refuses, and a reload asks first.
    Protect,
    /// Discard the unsaved changes without a question.
    Discard,
}

/// Which command a refused quit names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QuitScope {
    /// `:q` on the last window.
    Window,
    /// `:qa`.
    All,
}

/// What the editor does when the removed buffer was the only loaded one.
///
/// With [`OtherWindows`], this is the whole difference between closing a buffer
/// and unloading one. Every other step of the removal is shared. See
/// `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LastBuffer {
    /// Open the scratch buffer and keep the editor open, like `<leader>x`.
    OpenScratch,
    /// End the editor, like Neovim's `:q`.
    CloseEditor,
}

/// What happens to the unfocused windows that show the removed buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OtherWindows {
    /// Close each of them, like Neovim's `:bd`.
    Close,
    /// Show the replacement buffer in each of them.
    Follow,
}

impl LastBuffer {
    /// Returns the message that the completed removal writes.
    const fn note(self) -> &'static str {
        match self {
            Self::OpenScratch => "the buffer is unloaded",
            Self::CloseEditor => "the buffer is closed",
        }
    }
}

impl Session {
    /// Ends this editor after its last window closed.
    ///
    /// The standalone loop reads [`Session::run_state`], and an embedding host
    /// reads the close request of the input that produced it. See
    /// `docs/embedding.md`.
    fn close_editor(&mut self) {
        self.close_editor_keeping(&BTreeSet::new());
        self.note_request(InputRequest::CloseRequested);
    }

    /// Ends this editor and keeps the recovery records of the named buffers.
    pub(super) fn close_editor_keeping(&mut self, keep: &BTreeSet<BufferId>) {
        // A buffer that is still modified here loses its changes by request.
        for buffer in self.buffers.ids() {
            if !keep.contains(&buffer) {
                self.close_recovery(buffer);
            }
        }
        self.run = RunState::Finished;
    }

    /// Ends the Insert session before the active buffer changes.
    ///
    /// The mode and the session describe the buffer that the keys changed, so
    /// the session removes an unused automatic indent there. The last change
    /// stays available to `.`.
    pub(super) fn leave_edited_buffer(&mut self) {
        let buffer = self.follow.followed;
        let mut state = self.view_of(buffer);
        let mut editing = mem::take(&mut self.editing);
        if self.buffers.get(buffer).is_some() {
            let outcome = self.edit_buffer(
                buffer,
                None,
                &mut editing,
                &mut state,
                |editing, context, window| editing.leave_buffer(context, window),
            );
            self.report(outcome);
        }
        self.editing = editing;
    }

    /// Closes the window that asked for a completed save, under the `:q` rule.
    ///
    /// The focus can move while the save runs. Another focused region then
    /// keeps the focus. A window that is gone or shows another buffer stays.
    pub(super) fn close_saved_window(&mut self, region: WindowId, buffer: BufferId) -> Redraw {
        let focused = self.windows.focused_region();
        let is_window = self.windows.buffer(region).is_some();
        if is_window && self.windows.buffer(region) != Some(buffer) {
            return Redraw::Skipped;
        }
        if focused == region {
            return self.close_window(UnsavedChanges::Protect);
        }
        // The sidebar asked and lost the focus, or the window is gone.
        if !is_window {
            return Redraw::Skipped;
        }
        if self.windows.window_count() == 1 {
            // The sidebar holds the focus beside the last window.
            if self.save_pending(None) {
                return self.wait_blocking(BlockingFile::CloseWindow {
                    region,
                    buffer,
                    unsaved: UnsavedChanges::Protect,
                });
            }
            match self.quit_blocker(None) {
                Some(blocker) => self.refuse_quit(blocker, QuitScope::Window),
                None => self.close_editor(),
            }
            return Redraw::Needed;
        }
        // A focused sidebar keeps the last editor window behind it, so both
        // return after the close.
        let editor_window = self.windows.focused_window();
        self.windows.focus_region(region);
        // A constrained layout can refuse the focus of a hidden window, and a
        // close would then remove another window.
        if self.windows.focused_region() == region {
            let outcome = self.windows.close_focused();
            debug_assert!(matches!(outcome, CloseOutcome::Closed(_)));
        }
        if editor_window != region {
            self.windows.focus_region(editor_window);
        }
        self.windows.focus_region(focused);
        self.follow_focused_window();
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Closes the focused window and ends the editor after the last window.
    ///
    /// Every close command passes through this method, so the active buffer
    /// follows the focus here. `:q` keeps every change, and it refuses to close
    /// the last window while a buffer blocks the quit (D-003). `:q!` discards
    /// the changes of the buffer that only the closed window shows (D-008). A
    /// close of the focused sidebar hides it and touches no buffer.
    pub(super) fn close_window(&mut self, unsaved: UnsavedChanges) -> Redraw {
        let mode = self.editing.mode();
        let sidebar = self.windows.focused_region() != self.windows.focused_window();
        let window = self.windows.focused_window();
        let buffer = self.active();
        let discard = !sidebar && unsaved == UnsavedChanges::Discard;
        let quits = !sidebar && self.windows.window_count() == 1;
        // A quit waits for every save, and a window close for the save of its
        // buffer. A sidebar close touches no buffer.
        if !sidebar && self.save_pending((!quits).then_some(buffer)) {
            return self.wait_blocking(BlockingFile::CloseWindow {
                region: window,
                buffer,
                unsaved,
            });
        }
        if quits {
            let Some(blocker) = self.quit_blocker(discard.then_some(buffer)) else {
                self.close_editor();
                return Redraw::Needed;
            };
            if discard {
                self.discard_changes(buffer);
            }
            self.refuse_quit(blocker, QuitScope::Window);
        } else {
            let shown_elsewhere = self
                .windows
                .window_ids()
                .into_iter()
                .any(|other| other != window && self.windows.buffer(other) == Some(buffer));
            match self.windows.apply(Command::CloseWindow) {
                WindowOutcome::Changed => {}
                WindowOutcome::LastWindow => {
                    debug_assert!(false, "the tree holds another window or a sidebar");
                    return Redraw::Skipped;
                }
                WindowOutcome::Ignored | WindowOutcome::Unchanged => return Redraw::Skipped,
            }
            self.follow_focused_window();
            if discard && !shown_elsewhere {
                self.discard_changes(buffer);
            }
        }
        self.settle_after_close(mode);
        Redraw::Needed
    }

    /// Closes the window that a waiting close named.
    ///
    /// A window that is gone, or that shows another buffer, stays.
    pub(super) fn close_named_window(
        &mut self,
        region: WindowId,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    ) -> Redraw {
        if self.windows.buffer(region) != Some(buffer) {
            return Redraw::Skipped;
        }
        let focused = self.windows.focused_region();
        self.windows.focus_region(region);
        // A constrained layout can refuse the focus of a hidden window.
        if self.windows.focused_region() != region {
            return Redraw::Skipped;
        }
        self.follow_focused_window();
        let redraw = self.close_window(unsaved);
        if focused != region {
            self.windows.focus_region(focused);
            self.follow_focused_window();
        }
        redraw
    }

    /// Ends the editor, as `:qa` and `:qa!` do.
    pub(super) fn quit_all(&mut self, unsaved: UnsavedChanges) -> Redraw {
        if self.save_pending(None) {
            return self.wait_blocking(BlockingFile::QuitAll { unsaved });
        }
        let mode = self.editing.mode();
        let blocker = match unsaved {
            UnsavedChanges::Protect => self.quit_blocker(None),
            UnsavedChanges::Discard => None,
        };
        let Some(blocker) = blocker else {
            self.close_editor();
            return Redraw::Needed;
        };
        self.refuse_quit(blocker, QuitScope::All);
        self.settle_after_close(mode);
        Redraw::Needed
    }

    /// Returns the buffer whose unsaved changes block a quit.
    ///
    /// This is the only owner of that rule. The buffer of the focused window
    /// comes first, then the buffers of the other windows from the first leaf,
    /// and then the hidden buffers from the oldest. A buffer that the user
    /// discarded blocks no quit: `discarded` names the one that the running
    /// command discards, and the pending discards name the earlier ones.
    fn quit_blocker(&self, discarded: Option<BufferId>) -> Option<BufferId> {
        self.quit_blocker_except(discarded.as_slice())
    }

    /// [`Session::quit_blocker`] without the named buffers.
    pub(super) fn quit_blocker_except(&self, excluded: &[BufferId]) -> Option<BufferId> {
        let focused = self.windows.buffer(self.windows.focused_window());
        let shown = self
            .windows
            .window_ids()
            .into_iter()
            .filter_map(|window| self.windows.buffer(window));
        focused
            .into_iter()
            .chain(shown)
            .chain(self.buffers.ids())
            .find(|id| {
                !excluded.contains(id)
                    && self.buffers.get(*id).is_some_and(|file| {
                        file.is_modified()
                            && self.files.discards.get(id) != Some(&file.text().revision())
                    })
            })
    }

    /// Refuses a quit: shows the blocking buffer and names it.
    ///
    /// A window that shows the buffer takes the focus. Otherwise the focused
    /// window shows the buffer.
    pub(super) fn refuse_quit(&mut self, blocker: BufferId, scope: QuitScope) {
        if self.windows.buffer(self.windows.focused_window()) != Some(blocker) {
            let shown = self
                .windows
                .window_ids()
                .into_iter()
                .find(|window| self.windows.buffer(*window) == Some(blocker));
            if let Some(window) = shown {
                self.windows.focus_region(window);
                self.follow_focused_window();
            }
        }
        // A constrained layout can refuse the focus of a hidden window.
        self.switch_to(blocker);
        let Some(file) = self.buffers.get(blocker) else {
            debug_assert!(false, "the quit rule names loaded buffers only");
            return;
        };
        let save = match file.target() {
            Some(_) => ":w",
            None => ":w <path>",
        };
        let discard = match scope {
            QuitScope::Window => "discard it with :q!",
            QuitScope::All => "discard every change with :qa!",
        };
        let message = format!(
            "{} holds unsaved changes; save it with {save} or {discard}",
            file.name()
        );
        self.set_message(message, MessageLevel::Error);
    }

    /// Restores the input state after a close moved the focus.
    ///
    /// A close keeps Insert mode, and it ends a selection.
    fn settle_after_close(&mut self, before: Mode) {
        let window = self.windows.focused_window();
        let Some(file) = self.buffers.get(self.active()) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        let mode = if before == Mode::Insert {
            Mode::Insert
        } else {
            Mode::Normal
        };
        // A cursor line that is not resident keeps the cursor of the window.
        let _ = self.editing.enter_mode(file.text(), state, mode);
        // The next window can show the same buffer with another cursor.
        self.settle_pointer_move();
        self.sync_context();
        self.reconcile_viewports(None);
    }

    /// Discards the unsaved changes of one buffer that no window shows.
    ///
    /// A buffer without a file name becomes empty at once. A file-backed buffer
    /// takes the content of its file through the reload path, which reads on a
    /// worker.
    fn discard_changes(&mut self, buffer: BufferId) {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        if !file.is_modified() {
            return;
        }
        if file.target().is_none() {
            self.discard_to_empty(buffer);
            return;
        }
        self.files.discards.insert(buffer, file.text().revision());
        self.start_discards();
    }

    /// Empties one buffer whose file holds no content.
    pub(super) fn discard_to_empty(&mut self, buffer: BufferId) -> Redraw {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        let empty = TextBuffer::from_text("", file.text().bytes_max())
            .expect("an empty text fits every byte limit");
        self.replace_buffer_text(
            buffer,
            empty,
            None,
            UnsavedText::Discard,
            ReloadOrigin::Discard,
        )
    }

    /// Reads the files of the pending discards when no file operation runs.
    pub(super) fn start_discards(&mut self) {
        if self.files.activity.is_busy() {
            return;
        }
        let mut targets = Vec::new();
        let mut pending = Vec::new();
        for (&buffer, &revision) in &self.files.discards {
            let Some(file) = self.buffers.get(buffer) else {
                continue;
            };
            let Some(target) = file.target().cloned() else {
                continue;
            };
            targets.push(ReloadTarget {
                buffer,
                target: target.clone(),
                bytes_max: file.text().bytes_max(),
                trigger: ReloadTrigger::Read,
            });
            pending.push(PendingReload {
                buffer,
                target,
                revision,
                unsaved: UnsavedText::Discard,
            });
        }
        if targets.is_empty() {
            self.files.discards.clear();
            return;
        }
        self.queue_file_request(
            FileRequest::Reload(ReloadRequest {
                targets,
                files: self.env.settings.files,
                state_directory: self.recovery.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: pending,
                origin: ReloadOrigin::Discard,
            },
        );
    }

    /// Ends the discards that one read answered.
    ///
    /// A read that failed leaves its buffer modified, so the old text never
    /// shows as saved.
    pub(super) fn finish_discards(&mut self, targets: &[PendingReload]) {
        for target in targets {
            if self.files.discards.get(&target.buffer) == Some(&target.revision) {
                self.files.discards.remove(&target.buffer);
            }
        }
    }

    /// Removes the active buffer from the buffer list, closes the other windows
    /// that show it, and opens the scratch buffer after the last one, as
    /// Neovim's `:bd` does.
    pub(super) fn unload_active(&mut self) -> Redraw {
        self.remove_active_buffer(LastBuffer::OpenScratch, OtherWindows::Close)
    }

    /// Removes the active buffer from the buffer list and ends the editor after
    /// the last one, as Neovim's `:q` does.
    pub(super) fn close_active(&mut self) -> Redraw {
        self.remove_active_buffer(LastBuffer::CloseEditor, OtherWindows::Follow)
    }

    /// Removes the buffer that a waiting removal named. A buffer that is gone
    /// removes nothing.
    pub(super) fn remove_named_buffer(&mut self, buffer: BufferId, last: LastBuffer) -> Redraw {
        if self.buffers.get(buffer).is_none() {
            return Redraw::Skipped;
        }
        let shown = self.active();
        let _ = self.switch_to(buffer);
        let redraw = match last {
            LastBuffer::OpenScratch => self.unload_active(),
            LastBuffer::CloseEditor => self.close_active(),
        };
        if shown != buffer && self.buffers.get(shown).is_some() {
            let _ = self.switch_to(shown);
        }
        redraw
    }

    /// Removes the active buffer from the buffer list.
    ///
    /// `last` names what happens when the removed buffer was the only loaded
    /// one, which is the single difference between closing and unloading.
    ///
    /// A buffer that still holds unsaved text stays, because removing it would
    /// destroy that text without an answer. The one exception is the last
    /// buffer of [`LastBuffer::CloseEditor`]: that removal ends the editor, so
    /// the quit rule of [`Session::close_window`] owns the unsaved text and
    /// refuses before anything is lost.
    ///
    /// `others` names what happens to the unfocused windows that show the
    /// removed buffer. The focused window always shows the replacement.
    fn remove_active_buffer(&mut self, last: LastBuffer, others: OtherWindows) -> Redraw {
        let id = self.active();
        // Stage the replacement before the removal, so no window ever points at
        // a buffer that the list no longer holds.
        // The previously used buffer follows, as Neovim's `:bd` shows the
        // alternate buffer. The lowest identity is the fallback for a buffer
        // that the order does not hold.
        let other = self
            .recent
            .most_recent_other(id)
            .or_else(|| self.buffers.ids().into_iter().find(|other| *other != id));
        let quits = other.is_none() && last == LastBuffer::CloseEditor;
        if self.save_pending((!quits).then_some(id)) {
            return self.wait_blocking(BlockingFile::RemoveBuffer { buffer: id, last });
        }
        if quits {
            return self.close_window(UnsavedChanges::Protect);
        }
        if self.active_buffer().is_modified() {
            let note = match self.active_buffer().target() {
                Some(_) => UNSAVED_UNLOAD_NOTE,
                None => UNSAVED_UNNAMED_UNLOAD_NOTE,
            };
            self.set_message(note, MessageLevel::Error);
            return Redraw::Needed;
        }
        let next = match other {
            Some(next) => next,
            None => {
                let scratch = FileBuffer::scratch(&self.env.settings.files);
                let Some(next) = self.buffers.insert(scratch) else {
                    debug_assert!(false, "one loaded buffer leaves room for a scratch buffer");
                    return Redraw::Skipped;
                };
                next
            }
        };
        let closed = self
            .document_path(self.active())
            .map(|path| LanguageRequest::Close { path });
        self.forget_buffer(id);
        if let Some(request) = closed {
            self.queue_language(request);
        }
        let focused = self.windows.focused_window();
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) != Some(id) {
                continue;
            }
            if others == OtherWindows::Close && window != focused {
                // The focused window stays in the tree, so no close ends it.
                // A window that the layout hides closes too.
                let outcome = self.windows.close(window);
                debug_assert!(matches!(outcome, CloseOutcome::Closed(_)));
                continue;
            }
            self.windows.set_buffer(window, next);
            // The window shows other text now, so its view restarts.
            self.restart_window_view(window);
        }
        let redraw = self.switch_to(next);
        self.set_message(last.note(), MessageLevel::Info);
        redraw.or(Redraw::Needed)
    }

    /// Removes one buffer from the list and from every state that names it.
    pub(super) fn forget_buffer(&mut self, id: BufferId) {
        self.close_recovery(id);
        self.buffers.remove(id);
        self.recent.forget(id);
        self.files.discards.remove(&id);
        self.language.forget(id);
        self.analysis.buffers.remove(&id);
        self.incoming.forget(id);
        self.follow_window.forget_buffer(id);
    }

    /// Shows one loaded buffer in the focused window.
    ///
    /// A window that starts to show other text restarts its cursor and its
    /// selection anchor, because both describe the previous buffer. Every other
    /// window keeps its own view.
    pub(super) fn switch_to(&mut self, id: BufferId) -> Redraw {
        let window = self.windows.focused_window();
        let previous = self.windows.buffer(window);
        self.windows.set_buffer(window, id);
        let shows_new_text = previous != Some(id);
        if shows_new_text {
            self.restart_window_view(window);
        }
        if self.follow.followed == id {
            return if shows_new_text {
                Redraw::Needed
            } else {
                Redraw::Skipped
            };
        }
        debug_assert!(
            self.buffers.get(id).is_some(),
            "a caller switches only to a loaded buffer"
        );
        self.follow_focused_window();
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Checks that the use order names only loaded buffers.
    pub(super) fn debug_assert_recent_loaded(&self) {
        debug_assert!(
            self.recent.ids().all(|id| self.buffers.get(id).is_some()),
            "the session forgets a buffer in the use order when it leaves the list"
        );
    }

    /// Restarts the view of one window at the top of the buffer that it shows.
    pub(super) fn restart_window_view(&mut self, window: WindowId) {
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the caller names a leaf of the window tree");
            return;
        };
        *state = state.showing_new_buffer();
    }
}

/// The message that a refused unload shows.
pub(super) const UNSAVED_UNLOAD_NOTE: &str =
    "the buffer holds unsaved changes; save it before the unload";

/// The message that a refused unload of a buffer without a file shows.
pub(super) const UNSAVED_UNNAMED_UNLOAD_NOTE: &str =
    "the buffer holds unsaved changes; save it with :w <path> before the unload";

#[cfg(test)]
#[path = "close_tests.rs"]
mod tests;
