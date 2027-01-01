//! The `impl Session` part of the follow window: `Space gf`, the pause rule,
//! the move to the newest incoming change, and the preview buffer.
//!
//! No other window moves. The follow window moves at once while another
//! window holds the focus. While it holds the focus itself, the move waits for
//! Normal mode without a pending key and without an open question. A move or
//! an edit of the user in it pauses it. See `docs/changes.md`.

use std::path::{Path, PathBuf};

use kvim_core::BufferRevision;
use kvim_editor::Cursor;
use kvim_input::Mode;
use kvim_ui::WindowId;
use kvim_workspace::BufferId;

use crate::changes::first_non_blank;
use crate::language::LanguageRequest;
use crate::session::Session;
use crate::session::file_ops::OpenTarget;
use crate::session::follow::{FollowOpen, FollowState, FollowTarget};
use crate::session::messages::file_counts;
use crate::session::types::Redraw;

/// The focused window, its buffer, its cursor, and the text revision before
/// one input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) struct FollowPlace {
    window: WindowId,
    buffer: Option<BufferId>,
    cursor: Cursor,
    revision: Option<BufferRevision>,
}

impl Session {
    /// Turns follow on for the focused window, off again, or resumes it.
    ///
    /// A resume jumps to the newest change when the input settles. A focus
    /// without a text window turns nothing on.
    pub(in crate::session) fn toggle_follow(&mut self) -> Redraw {
        let focused = self.windows.focused_window();
        if self.sidebar_has_focus() || self.windows.buffer(focused).is_none() {
            return Redraw::Skipped;
        }
        let _ = self.follow_window.toggle(focused);
        Redraw::Needed
    }

    /// Returns the focused window and what the user can change in it.
    pub(in crate::session) fn follow_place(&self) -> FollowPlace {
        let window = self.windows.focused_window();
        let buffer = self.windows.buffer(window);
        FollowPlace {
            window,
            buffer,
            cursor: self.cursor(),
            revision: buffer
                .and_then(|id| self.buffers.get(id))
                .map(|file| file.text().revision()),
        }
    }

    /// Pauses the follow window when one input of the user moved its cursor,
    /// changed its text, or showed another buffer in it.
    ///
    /// The same input makes a preview buffer that it touched a normal buffer.
    /// An input that only moved the focus changes nothing.
    pub(in crate::session) fn pause_follow_by_input(&mut self, before: FollowPlace) -> Redraw {
        let after = self.follow_place();
        if after.window != before.window || after == before {
            return Redraw::Skipped;
        }
        for buffer in [before.buffer, after.buffer].into_iter().flatten() {
            self.follow_window.touch(buffer);
        }
        if self.follow_window.window() == Some(after.window) && self.follow_window.pause() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Records the file that one burst named last as the newest change when
    /// no buffer holds it.
    ///
    /// A loaded file waits for its check. The setting
    /// `changes.follow_opens_files` off records no such file.
    pub(in crate::session) fn follow_burst(&mut self, last: Option<PathBuf>) {
        self.follow_window.note_burst(last.clone());
        if let Some(last) = last
            && self.env.settings.changes.follow_opens_files
            && self.buffers.find_path(&last).is_none()
        {
            self.follow_window.note_file(last);
        }
    }

    /// Records an outside change of one loaded buffer as the newest change.
    ///
    /// `line` is the first changed line, and `watched` names a check that a
    /// burst of the watcher started.
    pub(in crate::session) fn follow_change(
        &mut self,
        buffer: BufferId,
        line: usize,
        watched: bool,
    ) {
        let path = self
            .buffers
            .get(buffer)
            .and_then(|file| file.path())
            .map(Path::to_path_buf);
        self.follow_window
            .note_change(buffer, path.as_deref(), line, watched);
    }

    /// Moves the follow window to the newest incoming change when it may.
    ///
    /// A window that closed turns follow off. A file that no buffer holds
    /// opens on the file lane once that lane is free, and it becomes the
    /// preview buffer when the window shows it.
    pub(in crate::session) fn advance_follow(&mut self) -> Redraw {
        let Some(window) = self.follow_window.window() else {
            return Redraw::Skipped;
        };
        if !self.windows.window_ids().contains(&window) {
            self.follow_window.forget_window();
            return Redraw::Needed;
        }
        let redraw = self.settle_follow_open(window);
        let Some((_, target)) = self.follow_window.due() else {
            return redraw;
        };
        let target = target.clone();
        if window == self.windows.focused_window() && !self.follow_input_idle() {
            return redraw;
        }
        match target {
            FollowTarget::Buffer { buffer, line } => {
                if self.buffers.get(buffer).is_none() {
                    self.follow_window.moved();
                    return redraw;
                }
                self.follow_to(window, buffer, line).or(redraw)
            }
            FollowTarget::File(path) => {
                if let Some(buffer) = self.buffers.find_path(&path) {
                    return self.follow_to(window, buffer, 0).or(redraw);
                }
                if !self.env.settings.changes.follow_opens_files {
                    self.follow_window.moved();
                    return redraw;
                }
                if self.files.activity.is_busy() {
                    // The move waits for the lane, so it starts no question.
                    return redraw;
                }
                let Ok(request) = self.file_path(&path) else {
                    self.follow_window.moved();
                    return redraw;
                };
                let previous = self.windows.buffer(window).zip(self.windows.state(window));
                self.follow_window.opened(FollowOpen { path, previous });
                self.start_open(
                    request,
                    OpenTarget::Window {
                        window,
                        position: None,
                        typed: None,
                    },
                )
                .or(redraw)
            }
        }
    }

    /// Returns the winbar label of the follow window and the window.
    ///
    /// The count names the incoming changes that the user did not see yet. A
    /// file that no buffer holds counts as one change.
    pub(in crate::session) fn follow_label(&self) -> Option<(WindowId, String)> {
        let window = self.follow_window.window()?;
        Some((window, self.follow_window.label(self.unseen_changes())))
    }

    /// Returns the state of follow mode for a host.
    pub(crate) fn follow_state(&self) -> FollowState {
        let unseen = if self.follow_window.window().is_some() {
            self.unseen_changes()
        } else {
            0
        };
        self.follow_window.state(unseen)
    }

    /// Returns the incoming changes that the user did not see yet. A file
    /// that no buffer holds counts as one change.
    fn unseen_changes(&self) -> usize {
        self.change_list
            .incoming_paths()
            .map(|path| {
                self.buffers.find_path(path).map_or(1, |buffer| {
                    self.buffers.get(buffer).map_or(0, |file| {
                        self.incoming
                            .incoming_count(buffer, file.text().revision().generation())
                    })
                })
            })
            .sum()
    }

    /// Reports whether the keys of the follow window wait for nothing: Normal
    /// mode, no pending key, and no open question, prompt, or picker.
    fn follow_input_idle(&self) -> bool {
        self.editing.mode() == Mode::Normal
            && self.resolver.pending_keys().is_empty()
            && self.resolver.snapshot().phases.is_idle()
            && !self.confirmation.is_open()
            && self.prompt.line.is_none()
            && self.picker.open.is_none()
            && !self.holds_input()
    }

    /// Shows one buffer in the follow window with the cursor on `line`.
    ///
    /// The cursor lands on the first non-blank character, and the view
    /// scrolls that line into view. The move records no jump and marks no
    /// change as seen.
    fn follow_to(&mut self, window: WindowId, buffer: BufferId, line: usize) -> Redraw {
        self.follow_window.moved();
        if self.windows.buffer(window) != Some(buffer) {
            if window == self.windows.focused_window() {
                let _ = self.switch_to(buffer);
            } else {
                self.windows.set_buffer(window, buffer);
                self.restart_window_view(window);
                self.recent.touch(buffer);
            }
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Needed;
        };
        let text = file.text();
        let line = line.min(file_counts(text).0.saturating_sub(1));
        let Ok(column) = first_non_blank(text, line) else {
            return self.follow_far_line(window, buffer, line);
        };
        if let Some(state) = self.windows.state_mut(window) {
            // A line that is not resident keeps the cursor of the window.
            let _ = self.editing.move_to(text, state, line, column);
        }
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Takes the buffer that the open of follow loaded as the preview buffer.
    ///
    /// The previous preview closes while the user did not touch it. A file
    /// that the open found missing was deleted, so the window shows its
    /// previous buffer and view again, and the empty buffer closes.
    fn settle_follow_open(&mut self, window: WindowId) -> Redraw {
        let Some(open) = self.follow_window.opening() else {
            return Redraw::Skipped;
        };
        let Some(shown) = self.windows.buffer(window) else {
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(shown) else {
            return Redraw::Skipped;
        };
        if file.path() != Some(open.path.as_path()) {
            return Redraw::Skipped;
        }
        let missing = file.identity().is_none() && !file.is_modified();
        let previous = open.previous;
        if missing {
            self.follow_window.end_open();
            if let Some((buffer, state)) = previous
                && self.buffers.get(buffer).is_some()
            {
                if window == self.windows.focused_window() {
                    let _ = self.switch_to(buffer);
                } else {
                    self.windows.set_buffer(window, buffer);
                }
                if let Some(slot) = self.windows.state_mut(window) {
                    *slot = state;
                }
                self.close_unshown(shown);
                self.reconcile_viewports(None);
            }
            return Redraw::Needed;
        }
        if let Some(old) = self.follow_window.take_preview(shown) {
            self.close_unshown(old);
        }
        Redraw::Needed
    }

    /// Closes one unmodified buffer that no window shows.
    fn close_unshown(&mut self, buffer: BufferId) {
        let shown = self
            .windows
            .window_ids()
            .into_iter()
            .any(|window| self.windows.buffer(window) == Some(buffer));
        let Some(file) = self.buffers.get(buffer) else {
            return;
        };
        if shown
            || file.is_modified()
            || self.paste_targets(buffer)
            || self.save_pending(Some(buffer))
        {
            return;
        }
        let closed = self
            .document_path(buffer)
            .map(|path| LanguageRequest::Close { path });
        self.forget_buffer(buffer);
        if let Some(request) = closed {
            self.queue_language(request);
        }
    }
}

#[cfg(test)]
#[path = "follow_tests.rs"]
mod tests;
