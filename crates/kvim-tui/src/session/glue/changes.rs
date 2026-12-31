//! The `impl Session` part of the incoming changes.
//!
//! An outside change records its hunks, each edit moves the ranges, and a
//! cursor move of the user onto a range ends it. `]c` and `[c` step between
//! the changes, `Space gp` shows the previous text of one, and `Space gx`
//! ends every incoming range. See `docs/changes.md`.

use std::num::NonZeroU32;
use std::sync::Arc;

use kvim_core::{LineHunk, MergeConflict, TextBuffer};
use kvim_editor::Cursor;
use kvim_ui::WindowId;
use kvim_workspace::BufferId;

use crate::changes::{ChangeKind, PreviousText, step};
use crate::language::{FLOAT_ROWS_MAX, Float};
use crate::session::Session;
use crate::session::messages::{MessageLevel, file_counts};
use crate::session::source_reports::TakenReport;
use crate::session::types::Redraw;
use crate::source_report::host_hunks;

/// The message that a step without any change shows.
pub(in crate::session) const NO_CHANGE_NOTE: &str = "the buffer holds no change";

/// The message that `]c` at the last change shows.
pub(in crate::session) const LAST_CHANGE_NOTE: &str = "the last change of the buffer";

/// The message that `[c` at the first change shows.
pub(in crate::session) const FIRST_CHANGE_NOTE: &str = "the first change of the buffer";

/// The message that `Space gp` shows on a line without a change.
pub(in crate::session) const NO_CHANGE_AT_CURSOR_NOTE: &str = "no change at the cursor";

/// The message that `Space gp` shows for a change that only added lines.
pub(in crate::session) const ADDED_CHANGE_NOTE: &str = "the change only added lines";

/// The message that `Space gx` shows without an incoming change.
pub(in crate::session) const NO_INCOMING_NOTE: &str = "the buffer holds no incoming change";

/// The title band of the float of an incoming change.
const PREVIOUS_TITLE: &str = " Previous text ";

/// The title band of the float of a conflict, which shows the lines of the file.
const FILE_TITLE: &str = " File text ";

/// The title band of the float of a commit change.
const COMMITTED_TITLE: &str = " Committed text ";

/// The rows that one float reads, one more than it shows, so the float
/// shows its clip note.
const PREVIOUS_LINES_MAX: usize = FLOAT_ROWS_MAX + 1;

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
    /// change. A report of a host labels the change, and its ranges replace
    /// the hunks when they fit the text. The setting `changes.incoming_highlights` off records nothing.
    /// The caller moved the older ranges over the change first.
    pub(in crate::session) fn record_incoming(
        &mut self,
        buffer: BufferId,
        hunks: &[LineHunk],
        before: TextBuffer,
        report: Option<&TakenReport>,
    ) {
        if !self.env.settings.changes.incoming_highlights || hunks.is_empty() {
            return;
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        let lines = file_counts(text).0;
        let host = report.and_then(|report| host_hunks(&report.ranges, hunks, lines));
        self.incoming.record(
            buffer,
            text.revision().generation(),
            host.as_deref().unwrap_or(hunks),
            lines,
            &PreviousText::new(
                Arc::new(before),
                report.map(|report| Arc::clone(&report.label)),
            ),
        );
        self.note_incoming_buffer(buffer);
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
        report: Option<&TakenReport>,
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
            &PreviousText::new(
                Arc::new(file_text),
                report.map(|report| Arc::clone(&report.label)),
            ),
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

impl Session {
    /// Moves the cursor to the next or the previous change of the active
    /// buffer, `count` times.
    ///
    /// The incoming changes come first while one exists, and the commit
    /// changes otherwise. The cursor lands on the first non-blank character
    /// of the first line, and the visit marks the change as seen. No step
    /// wraps. A step past the last change reports that fact and names the
    /// next file of the change list, which a second step opens.
    pub(in crate::session) fn step_change(
        &mut self,
        forward: bool,
        count: Option<NonZeroU32>,
    ) -> Redraw {
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let text = file.text();
        let generation = text.revision().generation();
        let mut changes: Vec<(usize, usize)> = self
            .incoming
            .ranges(buffer, generation)
            .iter()
            .map(|range| (range.first(), range.end()))
            .collect();
        if changes.is_empty()
            && let Some(marks) = self.commit.marks(buffer)
        {
            changes = marks.changes(file_counts(text).0);
        }
        if changes.is_empty() {
            return self.step_into_file(forward, NO_CHANGE_NOTE);
        }
        let mut line = self.cursor().line().get();
        let mut moved = false;
        for _ in 0..count.map_or(1, NonZeroU32::get) {
            let Some(next) = step(&changes, line, forward) else {
                break;
            };
            line = next;
            moved = true;
        }
        if !moved {
            let note = if forward {
                LAST_CHANGE_NOTE
            } else {
                FIRST_CHANGE_NOTE
            };
            return self.step_into_file(forward, note);
        }
        let column = text.line_index(line).map_or(0, |index| {
            text.line_text(index)
                .chars()
                .take_while(|character| character.is_whitespace())
                .count()
        });
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        self.incoming.mark_seen(buffer, generation, line);
        Redraw::Needed
    }

    /// Shows the previous text of the change under the cursor in a float.
    ///
    /// An incoming change shows the lines before the outside change and the
    /// name of its source, a conflict shows the lines of the file, and a
    /// commit change shows the committed lines.
    pub(in crate::session) fn show_change(&mut self) -> Redraw {
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let generation = file.text().revision().generation();
        let line = self.cursor().line().get();
        let (title, sources, lines) =
            if let Some(range) = self.incoming.at(buffer, generation, line) {
                let title = match range.kind() {
                    ChangeKind::Incoming => PREVIOUS_TITLE,
                    ChangeKind::Conflict => FILE_TITLE,
                };
                let sources = range.sources().join(", ");
                (title, sources, range.previous_lines(PREVIOUS_LINES_MAX))
            } else if let Some(span) = self
                .commit
                .marks(buffer)
                .and_then(|marks| marks.committed_lines(line))
            {
                let base = self.commit.marks_base(buffer);
                let lines = (span.start..span.end)
                    .take(PREVIOUS_LINES_MAX)
                    .map_while(|line| {
                        let base = base?;
                        base.line_index(line)
                            .ok()
                            .map(|index| base.line_text(index))
                    })
                    .collect();
                (COMMITTED_TITLE, String::new(), lines)
            } else {
                self.set_message(NO_CHANGE_AT_CURSOR_NOTE, MessageLevel::Info);
                return Redraw::Needed;
            };
        if lines.is_empty() && sources.is_empty() {
            self.set_message(ADDED_CHANGE_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        }
        let mut body = String::new();
        if !sources.is_empty() {
            body.push_str("source: ");
            body.push_str(&sources);
            body.push('\n');
        }
        for line in &lines {
            body.push_str(line);
            body.push('\n');
        }
        self.language_wait.show_float(Float::text(title, &body));
        Redraw::Needed
    }

    /// Marks every incoming change of the active buffer as seen.
    ///
    /// A conflict stays, because only its resolution ends it.
    pub(in crate::session) fn mark_changes_seen(&mut self) -> Redraw {
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let generation = file.text().revision().generation();
        if !self.incoming.mark_all_seen(buffer, generation) {
            self.set_message(NO_INCOMING_NOTE, MessageLevel::Info);
        }
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
