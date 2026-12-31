//! The jump list of the session: the recorded positions and the moves between
//! them.
//!
//! See `docs/input-actions.md`.

use kvim_core::TextRead;
use std::path::Path;

use kvim_language::{DocumentPosition, buffer_position};
use kvim_workspace::FileBuffer;

use super::Session;
use super::language_ops::OUTSIDE_BUFFER_NOTE;
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::jumps::{JumpDirection, JumpEntry, JumpStep};
use crate::language::PendingPosition;
use kvim_core::NotResident;

impl Session {
    /// Moves the cursor to one jump target of the active buffer.
    pub(super) fn move_to_target(&mut self, position: PendingPosition) -> Redraw {
        match position {
            PendingPosition::Document(position) | PendingPosition::Definition { position, .. } => {
                self.move_to_position(position)
            }
            PendingPosition::Recorded { line, column } => self.move_to_recorded(line, column),
        }
    }

    /// Places the cursor at one protocol position of the active buffer.
    pub(super) fn move_to_position(&mut self, position: DocumentPosition) -> Redraw {
        let Some(active) = self.buffers.get(self.active()) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Redraw::Skipped;
        };
        let text = active.text();
        let place = |target| -> TextRead<_> {
            Ok((text.char_to_line(target)?, text.char_to_column(target)?))
        };
        let (line, column) = match buffer_position(position, text) {
            Ok(Ok(target)) => match place(target) {
                Ok((line, column)) => (line.get(), column.get()),
                Err(NotResident) => return self.out.not_resident(),
            },
            Ok(Err(_)) => {
                self.set_message(OUTSIDE_BUFFER_NOTE, MessageLevel::Warning);
                return Redraw::Needed;
            }
            Err(NotResident) => return self.out.not_resident(),
        };
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Places the cursor at one recorded line and column of the active buffer.
    ///
    /// The position comes from an earlier moment of the same text, so an edit
    /// may have removed the line that it names. [`Session::place_cursor`] clamps
    /// through the editor, so a line past the end of the buffer lands on the
    /// last line and the column lands inside that line. The editor therefore
    /// adjusts no recorded position while the user types, and the edit path
    /// stays free of that work. See `docs/windows.md`.
    fn move_to_recorded(&mut self, line: usize, column: usize) -> Redraw {
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Returns the entry that names the position of the cursor now.
    ///
    /// The entry carries the display path beside the buffer identity, so a step
    /// back into a buffer that the editor has dropped reopens its file.
    fn jump_entry(&self) -> JumpEntry {
        let cursor = self.cursor();
        let path = self
            .buffers
            .get(self.active())
            .and_then(FileBuffer::path)
            .map(Path::to_path_buf);
        JumpEntry::new(
            self.active(),
            path,
            cursor.line().get(),
            cursor.column().get(),
        )
    }

    /// Records the position that the cursor holds now in the focused window.
    ///
    /// Every jump records its starting position *before* it moves the cursor. A
    /// record after the move would store the destination, and the backward step
    /// would then move nothing. The list belongs to the window, so a focus move
    /// never carries a recorded position into another window. See
    /// `docs/windows.md`.
    pub(super) fn record_jump(&mut self) {
        let entry = self.jump_entry();
        let window = self.windows.focused_window();
        let Some(jumps) = self.windows.jumps_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        jumps.push(entry);
    }

    /// Walks one entry through the jump list of the focused window.
    ///
    /// A backward step from the newest position records the current position
    /// first, so the matching forward step returns to it. Both ends of the list
    /// report themselves instead of moving the cursor.
    pub(super) fn jump(&mut self, direction: JumpDirection) -> Redraw {
        let current = self.jump_entry();
        let window = self.windows.focused_window();
        let Some(jumps) = self.windows.jumps_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return Redraw::Skipped;
        };
        let step = jumps.step(direction, current);
        match step {
            JumpStep::Moved(entry) => self.follow_jump_entry(&entry),
            JumpStep::AtOldest => {
                self.set_message(OLDEST_JUMP_NOTE, MessageLevel::Info);
                Redraw::Needed
            }
            JumpStep::AtNewest => {
                self.set_message(NEWEST_JUMP_NOTE, MessageLevel::Info);
                Redraw::Needed
            }
        }
    }

    /// Moves the cursor to one recorded position of the jump list.
    ///
    /// A buffer identity never returns after its buffer is gone, so a recorded
    /// identity either names the same buffer or names none. A loaded buffer
    /// therefore moves the cursor at once, and the focused window shows it first
    /// when it holds other text. A buffer that the editor dropped reopens
    /// through its recorded path, and a dropped buffer without a file reports
    /// that the position is unreachable.
    fn follow_jump_entry(&mut self, entry: &JumpEntry) -> Redraw {
        let line = entry.line();
        let column = entry.column();
        if self.buffers.get(entry.buffer()).is_some() {
            let shown = if entry.buffer() == self.active() {
                Redraw::Skipped
            } else {
                self.switch_to(entry.buffer())
            };
            return self.move_to_recorded(line, column).or(shown);
        }
        let Some(path) = entry.path() else {
            self.set_message(UNLOADED_JUMP_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        };
        self.open_at(
            path.to_path_buf(),
            PendingPosition::Recorded { line, column },
        )
        .or(Redraw::Needed)
    }
}

/// The message that a backward step at the oldest recorded position shows.
pub(super) const OLDEST_JUMP_NOTE: &str = "the jump list holds no older position";

/// The message that a forward step at the newest recorded position shows.
pub(super) const NEWEST_JUMP_NOTE: &str = "the jump list holds no newer position";

/// The message that a step into a buffer without a file shows.
///
/// The editor dropped the buffer and no file holds its text, so nothing can
/// bring the recorded position back.
pub(super) const UNLOADED_JUMP_NOTE: &str = "the jump target buffer is gone";

#[cfg(test)]
#[path = "jumps_tests.rs"]
mod tests;
