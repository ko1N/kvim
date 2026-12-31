//! The follow window: the one window whose view follows incoming changes.
//!
//! The model is pure. It holds the window, the pause state, the newest change,
//! and the preview buffer that follow opened. The session glue moves the
//! window. No timer decides anything: the state of the input does. See
//! `docs/changes.md`.

use std::path::{Path, PathBuf};

use kvim_editor::WindowState;
use kvim_ui::WindowId;
use kvim_workspace::BufferId;

/// The place that the follow window moves to next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FollowTarget {
    /// The first changed line of a loaded buffer.
    Buffer {
        /// The buffer that took the change.
        buffer: BufferId,
        /// The zero-based first line of the change.
        line: usize,
    },
    /// A file of the workspace that no buffer holds.
    File(PathBuf),
}

/// The state of follow mode that a host reads.
///
/// The count names the incoming changes that the user did not see yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowState {
    /// No window follows.
    Off,
    /// One window follows the newest change.
    Following {
        /// The incoming changes that the user did not see yet.
        unseen: usize,
    },
    /// A move or an edit of the user paused the follow window.
    Paused {
        /// The incoming changes that the user did not see yet.
        unseen: usize,
    },
}

/// What one press of `Space gf` did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FollowToggle {
    /// The focused window follows now.
    On,
    /// No window follows any more.
    Off,
    /// The paused follow window follows again and jumps to the newest change.
    Resumed,
}

/// The open that follow started, with the view that it replaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FollowOpen {
    /// The file that the open reads.
    pub(super) path: PathBuf,
    /// The buffer and the view of the window before the open.
    pub(super) previous: Option<(BufferId, WindowState)>,
}

/// The follow window and its pending move.
///
/// The model holds one window, one target, and one preview buffer at most,
/// so it needs no bound (D-022).
#[derive(Debug, Default)]
pub(super) struct FollowWindow {
    /// The window that follows, or `None` while follow is off.
    window: Option<WindowId>,
    /// Whether a move or an edit of the user paused the window.
    paused: bool,
    /// The newest incoming change.
    newest: Option<FollowTarget>,
    /// Whether the window still has to move to `newest`.
    due: bool,
    /// The file that the newest burst of the watcher named last.
    ///
    /// A check of another file of that burst records its change and takes no
    /// move, so the window shows the file that the watcher named last.
    burst_last: Option<PathBuf>,
    /// The buffer that follow opened and that the user did not touch yet.
    preview: Option<BufferId>,
    /// The open that follow started and that did not show its file yet.
    opening: Option<FollowOpen>,
}

impl FollowWindow {
    /// Turns follow on for the focused window, off again, or resumes it.
    pub(super) fn toggle(&mut self, focused: WindowId) -> FollowToggle {
        match self.window {
            Some(window) if window == focused && self.paused => {
                self.paused = false;
                self.due = self.newest.is_some();
                FollowToggle::Resumed
            }
            Some(window) if window == focused => {
                *self = Self::default();
                FollowToggle::Off
            }
            _ => {
                let newest = self.newest.take();
                *self = Self {
                    window: Some(focused),
                    newest,
                    ..Self::default()
                };
                FollowToggle::On
            }
        }
    }

    /// Returns the follow window, or `None` while follow is off.
    pub(super) const fn window(&self) -> Option<WindowId> {
        self.window
    }

    /// Reports whether a move or an edit of the user paused the window.
    #[cfg(test)]
    pub(super) const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Pauses the follow window. Only `Space gf` resumes it.
    ///
    /// The call reports whether the state changed.
    pub(super) fn pause(&mut self) -> bool {
        let changed = self.window.is_some() && !self.paused;
        self.paused = self.window.is_some();
        changed
    }

    /// Records the file that one burst of the watcher named last.
    pub(super) fn note_burst(&mut self, last: Option<PathBuf>) {
        self.burst_last = last;
    }

    /// Records a change of a file that no buffer holds as the newest change.
    pub(super) fn note_file(&mut self, path: PathBuf) {
        self.newest = Some(FollowTarget::File(path));
        self.due = true;
    }

    /// Records an outside change of one loaded buffer as the newest change.
    ///
    /// `watched` names a check that a burst of the watcher started. A burst
    /// that named another file last leaves the newest change in place.
    pub(super) fn note_change(
        &mut self,
        buffer: BufferId,
        path: Option<&Path>,
        line: usize,
        watched: bool,
    ) {
        if watched
            && self
                .burst_last
                .as_deref()
                .is_some_and(|last| Some(last) != path)
        {
            return;
        }
        self.newest = Some(FollowTarget::Buffer { buffer, line });
        self.due = true;
    }

    /// Returns the window and the target of the move that waits.
    pub(super) fn due(&self) -> Option<(WindowId, &FollowTarget)> {
        let window = self.window?;
        if self.paused || !self.due {
            return None;
        }
        self.newest.as_ref().map(|target| (window, target))
    }

    /// Records that the window took the move that waited.
    pub(super) fn moved(&mut self) {
        self.due = false;
    }

    /// Records an open that follow started, which takes the move.
    pub(super) fn opened(&mut self, open: FollowOpen) {
        self.opening = Some(open);
        self.due = false;
    }

    /// Returns the open that follow started and that shows no file yet.
    pub(super) const fn opening(&self) -> Option<&FollowOpen> {
        self.opening.as_ref()
    }

    /// Ends the open that follow started without a preview buffer.
    pub(super) fn end_open(&mut self) {
        self.opening = None;
    }

    /// Makes the buffer that the open loaded the preview buffer.
    ///
    /// The call returns the previous preview buffer, which the session closes
    /// while the user did not touch it.
    pub(super) fn take_preview(&mut self, buffer: BufferId) -> Option<BufferId> {
        self.opening = None;
        self.preview.replace(buffer).filter(|old| *old != buffer)
    }

    /// Returns the preview buffer, or `None` while follow opened none.
    #[cfg(test)]
    pub(super) const fn preview(&self) -> Option<BufferId> {
        self.preview
    }

    /// Makes the preview buffer a normal buffer, because the user moved the
    /// cursor in it or edited it.
    pub(super) fn touch(&mut self, buffer: BufferId) {
        if self.preview == Some(buffer) {
            self.preview = None;
        }
    }

    /// Forgets a buffer that left the buffer list.
    pub(super) fn forget_buffer(&mut self, buffer: BufferId) {
        self.touch(buffer);
        if matches!(self.newest, Some(FollowTarget::Buffer { buffer: newest, .. }) if newest == buffer)
        {
            self.newest = None;
            self.due = false;
        }
    }

    /// Turns follow off, because its window closed.
    pub(super) fn forget_window(&mut self) {
        *self = Self::default();
    }

    /// Returns the state for `unseen` changes that the user did not see.
    pub(super) fn state(&self, unseen: usize) -> FollowState {
        match (self.window, self.paused) {
            (None, _) => FollowState::Off,
            (Some(_), false) => FollowState::Following { unseen },
            (Some(_), true) => FollowState::Paused { unseen },
        }
    }

    /// Returns the winbar label of the follow window.
    pub(super) fn label(&self, count: usize) -> String {
        if self.paused {
            format!("follow paused {count}")
        } else {
            format!("follow {count}")
        }
    }
}

#[cfg(test)]
#[path = "follow_tests.rs"]
mod tests;
