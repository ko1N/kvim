//! The question that kvim asks about one undecided recovery record (D-005).
//!
//! The question is a dialog. A window that cannot hold the dialog gets one line
//! on the message row. A key answers only a question that the last frame drew,
//! so a key that kvim read before that frame decides nothing. See
//! `docs/files.md` and "Crash Recovery" in `docs/neovim-parity.md`.

use std::cell::RefCell;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_ui::{
    Dialog, DialogChoice, DialogKey, DialogKeyOutcome, DialogOutcome, DialogPlacement,
    DialogPointerEvent, DialogPointerOutcome, DialogStyles,
};

use super::{RecoveryDecision, RecoveryIdentity, RecoveryStatus};
use crate::cells::text_cells;

/// How a window can show the question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QuestionForm {
    Dialog,
    /// One line on the message row.
    Line,
    /// Neither form fits, so kvim cannot ask.
    TooSmall,
}

/// What the last frame showed.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Drawn {
    Nothing,
    Dialog(DialogPlacement<RecoveryDecision>),
    Line,
}

/// What one input did to the question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QuestionInput {
    Answered(RecoveryDecision),
    /// The focus moved to another choice.
    Moved,
    Ignored,
}

/// The open question about the newest undecided record of one buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryQuestion {
    identity: RecoveryIdentity,
    /// Absent when the file name passes a bound of the dialog.
    dialog: Option<Dialog<RecoveryDecision>>,
    line: String,
    drawn: RefCell<Drawn>,
}

impl RecoveryQuestion {
    /// Creates the question about one record of the file `name`, which is number
    /// `position` of the `total` records of this round.
    pub(super) fn new(
        identity: RecoveryIdentity,
        name: &str,
        status: RecoveryStatus,
        position: usize,
        total: usize,
    ) -> Self {
        let question = format!("Unsaved changes from an earlier session were found for {name}");
        let mut body = Vec::new();
        if total > 1 {
            body.push(format!("Record {position} of {total}, newest first"));
        }
        let note = match status {
            RecoveryStatus::Current => "",
            RecoveryStatus::FileChanged => {
                body.push(format!(
                    "{name} changed on disk after these changes were made."
                ));
                body.push("Restore replaces the buffer text; u brings the disk text back.".into());
                ", which changed on disk since"
            }
            RecoveryStatus::FileGone => {
                body.push(format!("{name} no longer exists on disk."));
                body.push(
                    "Restore keeps the text in the buffer; :w creates the file again.".into(),
                );
                ", which no longer exists"
            }
        };
        let line = format!("{question}{note}: (r)estore, (d)iscard, (l)ater?");
        let dialog = Dialog::new(
            question,
            body,
            [
                DialogChoice::new(RecoveryDecision::Restore, "Restore").with_direct_key('r'),
                DialogChoice::new(RecoveryDecision::Discard, "Discard").with_direct_key('d'),
                DialogChoice::new(RecoveryDecision::Defer, "Later").with_direct_key('l'),
            ],
            RecoveryDecision::Defer,
            RecoveryDecision::Defer,
        )
        .and_then(|dialog| dialog.with_icon('⚠'))
        .ok();
        Self {
            identity,
            dialog,
            line,
            drawn: RefCell::new(Drawn::Nothing),
        }
    }

    pub(super) const fn identity(&self) -> &RecoveryIdentity {
        &self.identity
    }

    /// Returns how a window with these two areas shows the question.
    pub(super) fn form(&self, body: Rect, message: Rect) -> QuestionForm {
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.placement_for(body).is_ok())
        {
            QuestionForm::Dialog
        } else if !message.is_empty() && text_cells(&self.line) <= usize::from(message.width) {
            QuestionForm::Line
        } else {
            QuestionForm::TooSmall
        }
    }

    /// Reports whether no frame showed the question since it opened or since
    /// the last resize.
    pub(super) fn awaits_frame(&self) -> bool {
        *self.drawn.borrow() == Drawn::Nothing
    }

    pub(super) fn invalidate(&self) {
        self.drawn.replace(Drawn::Nothing);
    }

    /// Draws the form that fits and records it.
    pub(crate) fn render(
        &self,
        target: &mut CellBuffer,
        body: Rect,
        message: Rect,
        styles: DialogStyles,
        line_style: Style,
    ) {
        let drawn = match self.form(body, message) {
            QuestionForm::Dialog => self
                .dialog
                .as_ref()
                .and_then(|dialog| dialog.render(target, body, styles).ok())
                .map_or(Drawn::Nothing, Drawn::Dialog),
            QuestionForm::Line => {
                for x in message.left()..message.right() {
                    target[(x, message.y)].reset();
                }
                target.set_style(message, line_style);
                target.set_stringn(
                    message.x,
                    message.y,
                    &self.line,
                    usize::from(message.width),
                    line_style,
                );
                Drawn::Line
            }
            QuestionForm::TooSmall => Drawn::Nothing,
        };
        self.drawn.replace(drawn);
    }

    /// Applies one key to the question that the last frame showed.
    ///
    /// The line form shows no focus, so only a named key answers it. `Enter`
    /// and `Esc` answer the default, Later.
    pub(super) fn key(&mut self, key: DialogKey) -> QuestionInput {
        match (self.drawn.get_mut(), self.dialog.as_mut()) {
            (Drawn::Nothing, _) | (Drawn::Dialog(_), None) => QuestionInput::Ignored,
            (Drawn::Line, _) => match key {
                DialogKey::Char(value) => match value.to_ascii_lowercase() {
                    'r' => QuestionInput::Answered(RecoveryDecision::Restore),
                    'd' => QuestionInput::Answered(RecoveryDecision::Discard),
                    'l' => QuestionInput::Answered(RecoveryDecision::Defer),
                    _ => QuestionInput::Ignored,
                },
                DialogKey::Enter | DialogKey::Esc | DialogKey::CtrlC => {
                    QuestionInput::Answered(RecoveryDecision::Defer)
                }
                _ => QuestionInput::Ignored,
            },
            (Drawn::Dialog(_), Some(dialog)) => match dialog.drive_key(key) {
                DialogKeyOutcome::Interaction(DialogOutcome::Answered(decision)) => {
                    QuestionInput::Answered(decision)
                }
                DialogKeyOutcome::Interaction(DialogOutcome::Focused(_)) => QuestionInput::Moved,
                DialogKeyOutcome::Consumed => QuestionInput::Ignored,
            },
        }
    }

    /// Applies one pointer event to the dialog that the last frame showed.
    pub(super) fn pointer(&mut self, event: DialogPointerEvent) -> QuestionInput {
        let (Drawn::Dialog(placement), Some(dialog)) = (self.drawn.get_mut(), self.dialog.as_mut())
        else {
            return QuestionInput::Ignored;
        };
        match dialog.drive_pointer(event, placement) {
            DialogPointerOutcome::Interaction(DialogOutcome::Answered(decision)) => {
                QuestionInput::Answered(decision)
            }
            DialogPointerOutcome::Interaction(DialogOutcome::Focused(_)) => QuestionInput::Moved,
            DialogPointerOutcome::Consumed
            | DialogPointerOutcome::OutsidePopup
            | DialogPointerOutcome::PlacementMismatch => QuestionInput::Ignored,
        }
    }
}
