//! The one rule for how a question shows and when a key answers it.
//!
//! A question takes the first form that shows its complete text and its
//! answers: the dialog, then rows at the bottom of the editor. An editor that
//! holds neither form shows that it is too small. No key and no pointer event
//! answers a question that the last frame did not show. See
//! `docs/files.md` and `docs/input-actions.md`.

use std::cell::RefCell;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_ui::{
    Dialog, DialogKey, DialogKeyOutcome, DialogOutcome, DialogPlacement, DialogPointerEvent,
    DialogPointerOutcome, DialogStyles, LineInput,
};

use crate::cells::wrap_cells;

/// The text of an editor that cannot show the open question.
pub(super) const TOO_SMALL_FOR_QUESTION: &str = "window too small";

/// The answers that one question offers, however it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Answers<Id: 'static> {
    /// The key of each named choice, in lower case.
    pub(super) keys: &'static [(char, Id)],
    /// The choice that destroys nothing.
    pub(super) safe: Id,
}

/// What the last frame showed.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Shown<Id> {
    /// No frame showed the question since it opened or since the last resize.
    Nothing,
    Dialog(DialogPlacement<Id>),
    /// The complete text, in rows at the bottom of the editor.
    Rows,
    /// The report that the editor is too small. The question is not visible.
    TooSmall,
}

/// What one input did to the question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QuestionInput<Id> {
    Answered(Id),
    /// The focus moved to another choice.
    Moved,
    Ignored,
}

/// The visible side of one open question.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QuestionFace<Id: 'static> {
    /// Absent when a text of the question passes a bound of the dialog.
    dialog: Option<Dialog<Id>>,
    /// The question and its answers, for the rows form.
    text: String,
    answers: Answers<Id>,
    shown: RefCell<Shown<Id>>,
}

impl<Id: Copy + Eq + 'static> QuestionFace<Id> {
    pub(super) fn new(dialog: Option<Dialog<Id>>, text: String, answers: Answers<Id>) -> Self {
        Self {
            dialog,
            text,
            answers,
            shown: RefCell::new(Shown::Nothing),
        }
    }

    /// Reports whether no frame showed the question or its too-small report
    /// since it opened or since the last resize.
    pub(super) fn awaits_frame(&self) -> bool {
        *self.shown.borrow() == Shown::Nothing
    }

    /// Reports whether the last frame showed the question and its answers.
    pub(super) fn is_visible(&self) -> bool {
        matches!(*self.shown.borrow(), Shown::Dialog(_) | Shown::Rows)
    }

    pub(super) fn invalidate(&self) {
        self.shown.replace(Shown::Nothing);
    }

    /// Draws the form that fits and records it.
    ///
    /// The dialog stays inside `body`. The rows form and the report cover the
    /// bottom rows of `editor`.
    pub(super) fn render(
        &self,
        target: &mut CellBuffer,
        editor: Rect,
        body: Rect,
        styles: DialogStyles,
        rows_style: Style,
    ) {
        if let Some(placement) = self
            .dialog
            .as_ref()
            .and_then(|dialog| dialog.render(target, body, styles).ok())
        {
            self.shown.replace(Shown::Dialog(placement));
            return;
        }
        if editor.is_empty() {
            self.shown.replace(Shown::Nothing);
            return;
        }
        let height = usize::from(editor.height);
        let (rows, shown) = match text_rows(&self.text, editor.width, height) {
            Some(rows) => (rows, Shown::Rows),
            None => {
                let mut rows = wrap_cells(TOO_SMALL_FOR_QUESTION, usize::from(editor.width));
                rows.truncate(height);
                (rows, Shown::TooSmall)
            }
        };
        let count = u16::try_from(rows.len()).expect("the rows fit the editor height");
        let area = Rect::new(editor.x, editor.bottom() - count, editor.width, count);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                target[(x, y)].reset();
            }
        }
        target.set_style(area, rows_style);
        for (row, y) in rows.iter().zip(area.top()..area.bottom()) {
            target.set_stringn(area.x, y, row, usize::from(area.width), rows_style);
        }
        self.shown.replace(shown);
    }

    /// Applies one key to the question that the last frame showed.
    ///
    /// The rows form shows no focus, so only a named key answers it. `Enter`,
    /// `Esc`, and `Ctrl-C` answer the safe choice there.
    pub(super) fn key(&mut self, key: DialogKey) -> QuestionInput<Id> {
        match (self.shown.get_mut(), self.dialog.as_mut()) {
            (Shown::Nothing | Shown::TooSmall, _) | (Shown::Dialog(_), None) => {
                QuestionInput::Ignored
            }
            (Shown::Rows, _) => match key {
                DialogKey::Char(value) => self
                    .answers
                    .keys
                    .iter()
                    .find(|(named, _)| *named == value.to_ascii_lowercase())
                    .map_or(QuestionInput::Ignored, |&(_, id)| {
                        QuestionInput::Answered(id)
                    }),
                DialogKey::Enter | DialogKey::Esc | DialogKey::CtrlC => {
                    QuestionInput::Answered(self.answers.safe)
                }
                _ => QuestionInput::Ignored,
            },
            (Shown::Dialog(_), Some(dialog)) => match dialog.drive_key(key) {
                DialogKeyOutcome::Interaction(DialogOutcome::Answered(id)) => {
                    QuestionInput::Answered(id)
                }
                DialogKeyOutcome::Interaction(DialogOutcome::Focused(_)) => QuestionInput::Moved,
                DialogKeyOutcome::Consumed => QuestionInput::Ignored,
            },
        }
    }

    /// Applies one pointer event to the dialog that the last frame showed.
    pub(super) fn pointer(&mut self, event: DialogPointerEvent) -> QuestionInput<Id> {
        let (Shown::Dialog(placement), Some(dialog)) = (self.shown.get_mut(), self.dialog.as_mut())
        else {
            return QuestionInput::Ignored;
        };
        match dialog.drive_pointer(event, placement) {
            DialogPointerOutcome::Interaction(DialogOutcome::Answered(id)) => {
                QuestionInput::Answered(id)
            }
            DialogPointerOutcome::Interaction(DialogOutcome::Focused(_)) => QuestionInput::Moved,
            DialogPointerOutcome::Consumed
            | DialogPointerOutcome::OutsidePopup
            | DialogPointerOutcome::PlacementMismatch => QuestionInput::Ignored,
        }
    }

    #[cfg(test)]
    pub(super) fn dialog(&self) -> Option<&Dialog<Id>> {
        self.dialog.as_ref()
    }

    #[cfg(test)]
    pub(super) fn placement(&self) -> Option<DialogPlacement<Id>> {
        match &*self.shown.borrow() {
            Shown::Dialog(placement) => Some(placement.clone()),
            Shown::Nothing | Shown::Rows | Shown::TooSmall => None,
        }
    }
}

/// Returns the rows that show the complete text in `width` cells and at most
/// `height` rows.
///
/// Rows break between words. A text that needs more rows that way fills each
/// row completely, as Neovim does.
fn text_rows(text: &str, width: u16, height: usize) -> Option<Vec<String>> {
    let text = LineInput::shown(text);
    let width = usize::from(width);
    let words = wrap_cells(&text, width);
    // `wrap_cells` drops a character that is wider than a row.
    let complete = text
        .chars()
        .all(|value| LineInput::cells(value.encode_utf8(&mut [0; 4])) <= width);
    if complete && words.len() <= height {
        return Some(words);
    }
    let mut rows = vec![String::new()];
    let mut used = 0;
    for value in text.chars() {
        let cells = LineInput::cells(value.encode_utf8(&mut [0; 4]));
        if cells > width {
            return None;
        }
        if used + cells > width {
            if rows.len() == height {
                return None;
            }
            rows.push(String::new());
            used = 0;
        }
        rows.last_mut()
            .expect("the list starts with one row")
            .push(value);
        used += cells;
    }
    (rows.len() <= height).then_some(rows)
}

#[cfg(test)]
#[path = "question_tests.rs"]
mod tests;
