//! The undo steps of a large text in the form of the undo file.
//!
//! A step of the paged storage holds the text states on both sides of it and no
//! text. The undo file holds each step with its removed and its inserted texts
//! (D-046). This unit reads those texts from the states, and it rebuilds the
//! history of a saved large text from the recorded steps. The saved text keeps
//! its own pieces, so the rebuilt history reads the file as before.

use std::sync::Arc;

use super::super::coordinates::CharPosition;
use super::super::history_record::{RecordedChange, RecordedStep};
use super::super::paged::{PagedText, State};
use super::super::residency::{NotResident, TextRead};
use super::super::transaction::{CharRange, EditTransaction, TextChange};
use super::Edits;

impl PagedText {
    /// Returns the newest applied undo steps, oldest first, whose removed and
    /// inserted texts sum to `bytes_max` at most.
    ///
    /// An older step, and a step above the sum, stay in memory only. The walk
    /// measures each step before it reads the step's texts, so a larger step
    /// costs no read. A worker calls it, because it reads pages.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the source does not hold a page.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use kvim_core::{EditTransaction, LineEnding, MemoryPages, PagedText, TextChange};
    ///
    /// let pages = MemoryPages::new(b"one\n");
    /// let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    /// text.finish_load();
    /// let at = text.char_position(0).expect("the position exists");
    /// text.apply(&EditTransaction::single(at, TextChange::insert(at, "zero\n")))
    ///     .expect("the pages are resident")
    ///     .expect("the position fits the text");
    ///
    /// let steps = text.recorded_steps(1024).expect("the pages are resident");
    /// assert_eq!(steps[0].changes[0].inserted, "zero\n");
    /// assert!(text.recorded_steps(2).expect("the pages are resident").is_empty());
    /// ```
    pub fn recorded_steps(&self, bytes_max: usize) -> TextRead<Vec<RecordedStep>> {
        let mut steps = Vec::new();
        let mut bytes = 0_usize;
        for step in self.edits.history.iter().take(self.edits.applied).rev() {
            if step.changes.is_empty() {
                break;
            }
            let before = self.in_state(&step.before);
            let after = self.in_state(&step.after);
            for change in &step.changes {
                bytes = bytes
                    .saturating_add(before.bytes_of(change.start, change.removed_chars)?)
                    .saturating_add(after.bytes_of(change.new_start, change.inserted_chars)?);
            }
            if bytes > bytes_max {
                break;
            }
            let mut changes = Vec::with_capacity(step.changes.len());
            for change in &step.changes {
                changes.push(RecordedChange {
                    start: change.start,
                    removed: before.chars_text(change.start, change.removed_chars)?,
                    inserted: after.chars_text(change.new_start, change.inserted_chars)?,
                });
            }
            steps.push(RecordedStep {
                cursor_before: step.cursor_before.get(),
                lines_before: !step.before.no_line,
                lines_after: !step.after.no_line,
                changes,
            });
        }
        steps.reverse();
        Ok(steps)
    }

    /// Returns this saved text with the recorded steps below it as its undo
    /// history, or `None` when a step does not match the text that it reaches.
    ///
    /// The walk reverses the steps from this text and replays them, as the
    /// rope does. The text then keeps its own pieces, and it is saved. The load
    /// must be complete, because an edit at the end of a running load waits.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the source does not hold a page.
    pub fn with_recorded_history(&self, steps: &[RecordedStep]) -> TextRead<Option<Self>> {
        let mut older = self.clone();
        older.edits = Edits::new();
        for step in steps.iter().rev() {
            if step.lines_after == older.state.no_line {
                return Ok(None);
            }
            let Some(backward) = backward(step, &older)? else {
                return Ok(None);
            };
            if older.apply(&backward)?.is_err() {
                return Ok(None);
            }
        }
        let mut text = older;
        text.edits = Edits::new();
        for step in steps {
            let Some(forward) = step.forward() else {
                return Ok(None);
            };
            if text.apply(&forward)?.is_err() {
                return Ok(None);
            }
        }
        if text.len_chars() != self.len_chars() || text.state.no_line != self.state.no_line {
            return Ok(None);
        }
        // The replay reached the saved text. Its pieces become the saved ones.
        text.state = self.state.clone();
        if let Some(newest) = text.edits.history.back_mut() {
            Arc::make_mut(newest).after = self.state.clone();
        }
        text.edits.mark_saved();
        Ok(Some(text))
    }

    /// Returns a copy of the text in another state of its history.
    fn in_state(&self, state: &State) -> Self {
        let mut copy = self.clone();
        copy.state = state.clone();
        // A step in front of a save names the bytes of an older file.
        copy.enter_file();
        copy
    }

    /// Returns the bytes of `chars` characters from character `start`.
    fn bytes_of(&self, start: usize, chars: usize) -> TextRead<usize> {
        let first = self.prefix_at_char(start)?;
        let last = self.prefix_at_char(start + chars)?;
        Ok((last.bytes - first.bytes) as usize)
    }

    /// Returns the text of `chars` characters from character `start`.
    fn chars_text(&self, start: usize, chars: usize) -> TextRead<String> {
        self.range_text(range(start, start + chars)?)
    }
}

fn range(start: usize, end: usize) -> TextRead<CharRange> {
    CharRange::new(
        CharPosition::from_validated(start),
        CharPosition::from_validated(end),
    )
    .map_err(|_| NotResident)
}

/// Returns the transaction that reverses `step` on `newer`, or `None` when
/// `newer` does not hold the inserted texts.
fn backward(step: &RecordedStep, newer: &PagedText) -> TextRead<Option<EditTransaction>> {
    let mut changes = Vec::with_capacity(step.changes.len());
    // Each earlier change moves the later ones by its length difference.
    let mut shift: isize = 0;
    for change in &step.changes {
        let inserted_chars = change.inserted.chars().count();
        let Some(start) = change.start.checked_add_signed(shift) else {
            return Ok(None);
        };
        let end = start + inserted_chars;
        if end > newer.len_chars() || newer.chars_text(start, inserted_chars)? != change.inserted {
            return Ok(None);
        }
        changes.push(TextChange::replace(
            range(start, end)?,
            change.removed.clone(),
        ));
        let removed_chars = change.removed.chars().count();
        shift = shift
            .saturating_add_unsigned(inserted_chars)
            .saturating_sub_unsigned(removed_chars);
    }
    let Ok(transaction) = EditTransaction::new(CharPosition::from_validated(0), changes) else {
        return Ok(None);
    };
    Ok(Some(if step.lines_before {
        transaction
    } else {
        transaction.without_lines()
    }))
}

#[cfg(test)]
#[path = "paged_record_tests.rs"]
mod tests;
