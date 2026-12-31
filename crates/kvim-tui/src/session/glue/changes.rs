//! The `impl Session` part of the incoming changes.
//!
//! An outside change records its hunks, each edit moves the ranges, and a
//! cursor move of the user onto a range ends it. See `docs/changes.md`.

use std::sync::Arc;

use kvim_core::{LineHunk, MergeConflict, TextBuffer};
use kvim_editor::Cursor;
use kvim_ui::WindowId;
use kvim_workspace::BufferId;

use crate::changes::PreviousText;
use crate::session::Session;
use crate::session::messages::file_counts;
use crate::session::types::Redraw;

/// The focused window and its cursor before one input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) struct CursorPlace {
    window: WindowId,
    cursor: Cursor,
}

impl Session {
    /// Records the hunks of one outside change of a buffer as incoming lines.
    ///
    /// The old lines of the hunks name lines of `before`, the text before the
    /// change. The setting `changes.incoming_highlights` off records nothing.
    /// The caller moved the older ranges over the change first.
    pub(in crate::session) fn record_incoming(
        &mut self,
        buffer: BufferId,
        hunks: &[LineHunk],
        before: TextBuffer,
    ) {
        if !self.env.settings.changes.incoming_highlights || hunks.is_empty() {
            return;
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        self.incoming.record(
            buffer,
            text.revision().generation(),
            hunks,
            file_counts(text).0,
            &PreviousText::new(Arc::new(before), None),
        );
    }

    /// Records the lines where a merge kept the lines of the user.
    ///
    /// The file spans of the conflicts name lines of `file_text`. The conflicts
    /// paint whatever `changes.incoming_highlights` holds, because a save asks
    /// about them (D-009). The caller moved the older ranges over the merge
    /// first.
    pub(in crate::session) fn record_conflicts(
        &mut self,
        buffer: BufferId,
        conflicts: &[MergeConflict],
        file_text: TextBuffer,
    ) {
        if conflicts.is_empty() {
            return;
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        self.incoming.record_conflicts(
            buffer,
            text.revision().generation(),
            conflicts,
            file_counts(text).0,
            &PreviousText::new(Arc::new(file_text), None),
        );
    }

    /// Moves the incoming ranges of one buffer over the change that it just took.
    pub(in crate::session) fn move_incoming(&mut self, buffer: BufferId) {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        self.incoming
            .follow_edit(buffer, text.revision().generation(), text.line_splices());
    }

    /// Returns the focused window and its cursor before one input.
    pub(in crate::session) fn cursor_place(&self) -> CursorPlace {
        CursorPlace {
            window: self.windows.focused_window(),
            cursor: self.cursor(),
        }
    }

    /// Ends the incoming range under the cursor when the input moved it.
    ///
    /// Only a move of the user counts, so an input that changed the focus or
    /// left the cursor in place ends nothing.
    pub(in crate::session) fn mark_seen_by_cursor(&mut self, before: CursorPlace) -> Redraw {
        let after = self.cursor_place();
        if after.window != before.window || after.cursor == before.cursor {
            return Redraw::Skipped;
        }
        let Some(buffer) = self.windows.buffer(after.window) else {
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let generation = file.text().revision().generation();
        if self
            .incoming
            .mark_seen(buffer, generation, after.cursor.line().get())
        {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
