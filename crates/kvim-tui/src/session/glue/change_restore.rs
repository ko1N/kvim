//! The `impl Session` part of `Space gu`, which brings back the previous text
//! of one change.
//!
//! An incoming change takes the lines before the outside change, a conflict
//! takes the lines of the file, and a commit change takes the committed lines.
//! The replacement is one edit transaction, so one `u` undoes it. A change
//! whose base is gone changes nothing. See `docs/changes.md`.

use kvim_core::LineSpan;

use crate::changes::first_non_blank;
use crate::changes::{lines_text, replacing_lines};
use crate::commit_marks::LineMarks;
use crate::session::Session;
use crate::session::glue::changes::NO_CHANGE_AT_CURSOR_NOTE;
use crate::session::messages::MessageLevel;
use crate::session::out::NOT_RESIDENT_NOTE;
use crate::session::types::Redraw;
use kvim_core::NotResident;

/// The message that `Space gu` shows for a change whose previous text is gone.
pub(in crate::session) const BASE_GONE_NOTE: &str = "the previous text of the change is gone";

/// The message that `Space gu` shows while the commit marks describe an older
/// text of the buffer.
pub(in crate::session) const STALE_MARKS_NOTE: &str = "the commit marks are not current yet";

/// What `Space gu` found under the cursor.
enum Found {
    /// The lines of the buffer and the previous text that replaces them.
    Change(LineSpan, String),
    /// A message that explains why nothing changes.
    Note(&'static str),
}

impl Session {
    /// Replaces the lines of the change under the cursor with their previous
    /// text, as one undo step.
    ///
    /// The incoming layer answers first, as `Space gp` does. The cursor lands
    /// on the first non-blank character of the first replaced line.
    pub(in crate::session) fn restore_change(&mut self) -> Redraw {
        let (span, previous) = match self.change_to_restore() {
            Found::Change(span, previous) => (span, previous),
            Found::Note(note) => {
                self.set_message(note, MessageLevel::Info);
                return Redraw::Needed;
            }
        };
        let Some(file) = self.buffers.get(self.active()) else {
            return Redraw::Skipped;
        };
        let text = file.text();
        let cursor = self.cursor();
        let transaction = text
            .column_to_char(cursor.line(), cursor.column())
            .and_then(|cursor| replacing_lines(text, cursor, span, &previous));
        let Ok(transaction) = transaction else {
            return self.out.not_resident();
        };
        let Some(transaction) = transaction else {
            self.set_message(BASE_GONE_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        };
        let outcome = self.edit(|editing, context, window| {
            editing.apply_transaction(context, window, transaction)
        });
        self.sync_context();
        let _ = self.report(outcome);
        let Some(file) = self.buffers.get(self.active()) else {
            return Redraw::Needed;
        };
        let text = file.text();
        let line = span.start.min(text.line_count() - 1);
        let Ok(column) = first_non_blank(text, line) else {
            return self.out.not_resident();
        };
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Finds the change under the cursor of the active buffer and its
    /// previous text.
    fn change_to_restore(&self) -> Found {
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            return Found::Note(NO_CHANGE_AT_CURSOR_NOTE);
        };
        let text = file.text();
        let line = self.cursor().line().get();
        if let Some(range) = self.incoming.at(buffer, text.revision().generation(), line) {
            let span = LineSpan::new(range.first(), range.end());
            return match range.previous_text() {
                Ok(Some(previous)) => Found::Change(span, previous),
                Ok(None) => Found::Note(BASE_GONE_NOTE),
                Err(NotResident) => Found::Note(NOT_RESIDENT_NOTE),
            };
        }
        let hunk = match self.commit.marks(buffer) {
            None => return Found::Note(NO_CHANGE_AT_CURSOR_NOTE),
            // The commit holds no such file, so no committed text exists.
            Some(LineMarks::AllAdded) => return Found::Note(BASE_GONE_NOTE),
            Some(marks) => match marks.hunk_at(line) {
                None => return Found::Note(NO_CHANGE_AT_CURSOR_NOTE),
                Some(hunk) => hunk,
            },
        };
        if self.commit.marks_revision(buffer) != Some(text.revision()) {
            return Found::Note(STALE_MARKS_NOTE);
        }
        let Some(base) = self.commit.marks_base(buffer) else {
            return Found::Note(BASE_GONE_NOTE);
        };
        match lines_text(base, hunk.old) {
            Ok(Some(previous)) => Found::Change(hunk.new, previous),
            Ok(None) => Found::Note(BASE_GONE_NOTE),
            Err(NotResident) => Found::Note(NOT_RESIDENT_NOTE),
        }
    }
}

#[cfg(test)]
#[path = "change_restore_tests.rs"]
mod tests;
