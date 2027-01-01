//! The undo steps of one buffer in a form that a persistent record can hold.
//!
//! A caller reads the applied steps with [`TextBuffer::applied_steps`] and
//! stores each as a [`RecordedStep`]. A later session rebuilds the history with
//! [`TextBuffer::with_history`]: it walks the steps backward from the saved
//! text and replays them forward, so it needs no copy of an older text.
//! `docs/large-files.md` owns the rule (D-046).

use super::buffer::{BufferLines, LineEnding, TextBuffer};
use super::coordinates::CharPosition;
use super::history::AppliedTransaction;
use super::transaction::{CharRange, EditTransaction, TextChange};

/// One applied undo step of a buffer, read without a copy of its text.
#[derive(Clone, Copy, Debug)]
pub struct AppliedStep<'a> {
    entry: &'a AppliedTransaction,
}

impl AppliedStep<'_> {
    /// Returns the number of bytes of the removed and the inserted texts.
    #[must_use]
    pub fn text_bytes(&self) -> usize {
        self.entry
            .changes
            .iter()
            .map(|change| change.removed.len() + change.inserted.len())
            .sum()
    }

    /// Returns the number of changes of the step.
    #[must_use]
    pub fn change_count(&self) -> usize {
        self.entry.changes.len()
    }

    /// Copies the step into its recorded form.
    #[must_use]
    pub fn to_recorded(&self) -> RecordedStep {
        RecordedStep {
            cursor_before: self.entry.cursor_before.get(),
            lines_before: self.entry.lines_before == BufferLines::Held,
            lines_after: self.entry.lines_after == BufferLines::Held,
            changes: self
                .entry
                .changes
                .iter()
                .map(|change| RecordedChange {
                    start: change.start,
                    removed: change.removed.clone(),
                    inserted: change.inserted.clone(),
                })
                .collect(),
        }
    }
}

/// One change of a recorded step, with the text on both sides of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedChange {
    /// The first character of the change in the text before the step.
    pub start: usize,
    /// The text that the change removed.
    pub removed: String,
    /// The text that the change inserted.
    pub inserted: String,
}

/// One undo step in the form that a persistent record holds.
///
/// The changes ascend and never overlap, in the positions of the text before
/// the step, as the changes of an [`EditTransaction`] do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedStep {
    /// The cursor position before the step, which undo restores.
    pub cursor_before: usize,
    /// Whether the text before the step holds a line.
    pub lines_before: bool,
    /// Whether the text after the step holds a line.
    pub lines_after: bool,
    /// The changes of the step.
    pub changes: Vec<RecordedChange>,
}

impl RecordedStep {
    /// Returns the transaction that applies the step.
    pub(super) fn forward(&self) -> Option<EditTransaction> {
        let mut changes = Vec::with_capacity(self.changes.len());
        for change in &self.changes {
            let end = change.start.checked_add(change.removed.chars().count())?;
            let range = CharRange::new(
                CharPosition::from_validated(change.start),
                CharPosition::from_validated(end),
            )
            .ok()?;
            changes.push(TextChange::replace(range, change.inserted.clone()));
        }
        let cursor = CharPosition::from_validated(self.cursor_before);
        let transaction = EditTransaction::new(cursor, changes).ok()?;
        Some(if self.lines_after {
            transaction
        } else {
            transaction.without_lines()
        })
    }

    /// Returns the transaction that reverses the step on `newer`.
    ///
    /// Returns `None` when `newer` does not hold the inserted texts.
    fn backward(&self, newer: &TextBuffer) -> Option<EditTransaction> {
        let mut changes = Vec::with_capacity(self.changes.len());
        // Each earlier change moves the later ones by its length difference.
        let mut shift: isize = 0;
        for change in &self.changes {
            let inserted_chars = change.inserted.chars().count();
            let start = change.start.checked_add_signed(shift)?;
            let end = start.checked_add(inserted_chars)?;
            if end > newer.rope.len_chars() || newer.rope.slice(start..end) != change.inserted {
                return None;
            }
            let range = CharRange::new(
                CharPosition::from_validated(start),
                CharPosition::from_validated(end),
            )
            .ok()?;
            changes.push(TextChange::replace(range, change.removed.clone()));
            let removed_chars = change.removed.chars().count();
            shift = shift
                .checked_add_unsigned(inserted_chars)?
                .checked_sub_unsigned(removed_chars)?;
        }
        let transaction = EditTransaction::new(CharPosition::from_validated(0), changes).ok()?;
        Some(if self.lines_before {
            transaction
        } else {
            transaction.without_lines()
        })
    }
}

impl TextBuffer {
    /// Returns the undo steps below the current state, oldest first.
    ///
    /// The redo steps above the current state are not part of it.
    pub fn applied_steps(
        &self,
    ) -> impl DoubleEndedIterator<Item = AppliedStep<'_>> + ExactSizeIterator {
        self.history.applied().map(|entry| AppliedStep { entry })
    }

    /// Builds the buffer of a saved text with the recorded steps below it.
    ///
    /// The steps lead, oldest first, to `content`. The walk reverses them from
    /// `content`, then replays them forward, so undo reaches each step. The
    /// buffer starts at its saved state.
    ///
    /// Returns `None` when a step does not match the text that it reaches, or
    /// when the oldest text has another line ending than `content`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{CharRange, EditTransaction, RecordedStep, TextBuffer, TextChange};
    ///
    /// let mut buffer = TextBuffer::from_text("one\n");
    /// let start = buffer.char_position(0).expect("the position exists");
    /// let change = TextChange::insert(start, "zero\n");
    /// buffer.apply(EditTransaction::single(start, change)).expect("the change fits");
    ///
    /// let steps: Vec<RecordedStep> =
    ///     buffer.applied_steps().map(|step| step.to_recorded()).collect();
    /// let mut restored =
    ///     TextBuffer::with_history("zero\none\n", &steps).expect("the steps match");
    /// assert!(!restored.is_modified());
    /// assert!(restored.undo().is_some());
    /// assert_eq!(restored.to_string(), "one\n");
    /// ```
    #[must_use]
    pub fn with_history(content: &str, steps: &[RecordedStep]) -> Option<Self> {
        let file = Self::from_text(content);
        let mut older = file.clone();
        for step in steps.iter().rev() {
            if step.lines_after != (older.lines == BufferLines::Held) {
                return None;
            }
            let backward = step.backward(&older)?;
            older.apply(backward).ok()?;
        }
        let base = older.file_content().ok()?;
        drop(older);
        if LineEnding::detect(&base) != LineEnding::detect(content) {
            return None;
        }
        let mut buffer = Self::from_text(&base);
        for step in steps {
            buffer.apply(step.forward()?).ok()?;
        }
        if buffer.rope != file.rope || buffer.lines != file.lines {
            return None;
        }
        buffer.adopt_load_state(&file);
        buffer.mark_saved();
        Some(buffer)
    }
}

#[cfg(test)]
#[path = "history_record_tests.rs"]
mod tests;
