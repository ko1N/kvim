//! The yes-or-no question of the session: the action that waits for the
//! answer, the keys and the pointer of the dialog, and the confirmed action.
//!
//! See D-009 in `docs/decisions.md`.

use std::iter;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_terminal::{Chord, Key, KeyCode, PointerAction, PointerButton, PointerEvent};
use kvim_ui::{
    Cell, Dialog, DialogChoice, DialogKey, DialogPointerAction, DialogPointerButton,
    DialogPointerEvent, DialogStyles,
};
use kvim_workspace::{BufferId, FileIdentity, NamedEntry, TakenDestination};

use super::RecoveryDecision;
use super::effect::{Effects, Step};
use super::file_ops::save::{FormatBeforeSave, SaveAllRun};
use super::question::{Answers, QuestionFace, QuestionInput};
use super::recovery_question::RecoveryQuestion;
use super::types::Redraw;
use crate::language::AfterSave;
use crate::tree::TreeChange;

/// Converts one terminal-neutral Kvim key to the dialog vocabulary.
pub(super) fn dialog_key(key: Key) -> DialogKey {
    match (key.chord(), key.code()) {
        (Chord::Plain, KeyCode::Char(value)) => DialogKey::Char(value),
        (Chord::Plain, KeyCode::Left) => DialogKey::Left,
        (Chord::Plain, KeyCode::Right) => DialogKey::Right,
        (Chord::Plain, KeyCode::Up) => DialogKey::Up,
        (Chord::Plain, KeyCode::Down) => DialogKey::Down,
        (Chord::Plain, KeyCode::Enter) => DialogKey::Enter,
        (Chord::Plain, KeyCode::Esc) => DialogKey::Esc,
        (Chord::Ctrl, KeyCode::Char('c' | 'C')) => DialogKey::CtrlC,
        (Chord::Plain | Chord::Ctrl | Chord::CtrlAlt, _) => DialogKey::Unsupported,
    }
}

/// Converts one terminal-neutral Kvim pointer event to the dialog vocabulary.
pub(super) fn dialog_pointer_event(pointer: PointerEvent) -> DialogPointerEvent {
    let position = pointer.position();
    let button = |button| match button {
        PointerButton::Left => DialogPointerButton::Primary,
        PointerButton::Right => DialogPointerButton::Secondary,
        PointerButton::Middle => DialogPointerButton::Middle,
    };
    let action = match pointer.action() {
        PointerAction::Motion => DialogPointerAction::Motion,
        PointerAction::Press(value) => DialogPointerAction::Press(button(value)),
        PointerAction::Release(value) => DialogPointerAction::Release(button(value)),
        PointerAction::Drag(value) => DialogPointerAction::Drag(button(value)),
        PointerAction::Wheel(_) => DialogPointerAction::Wheel,
    };
    DialogPointerEvent {
        cell: Cell::new(position.column(), position.row()),
        action,
    }
}

/// The action that one confirmed question performs.
///
/// The editor holds one variant for each action that asks before it destroys
/// data. A variant names what the action destroys, never the staged operation,
/// because the world can change while the question waits. The confirmed arm
/// stages the operation again. See `docs/files.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConfirmedAction {
    /// Remove the named workspace entries.
    DeleteEntries {
        /// The entries that the question named.
        entries: Vec<NamedEntry>,
    },
    /// Replace the entries of the named destinations.
    ///
    /// The variant holds the change as well, because the destinations name
    /// what the overwrite destroys, not what it writes there. The change
    /// already names every path, so it reads no tree state again.
    Overwrite {
        /// The change that the user asked for.
        change: TreeChange,
        /// The destinations that the question named, with the kind that the
        /// staging observed.
        destinations: Vec<TakenDestination>,
    },
    /// Replace a file that changed on disk with the buffer text (D-009).
    ///
    /// Only the `y` key answers yes. Every other answer keeps the file.
    OverwriteChanged {
        buffer: BufferId,
        /// The state of the file that the question is about.
        found: FileIdentity,
        /// The step that follows the save, also after the answer no.
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
    },
    /// Read the file of the named buffer again and lose its changes.
    DiscardOnReload {
        /// The buffer that the question named.
        buffer: BufferId,
    },
    /// Report one message on the message line.
    ///
    /// The tests of the confirmation itself read that message, so they need no
    /// workspace and no destructive action. The variant is a test seam, never
    /// editor behavior.
    #[cfg(test)]
    Report,
}

/// The confirmation slot of one session.
///
/// At most one question waits, so a second request opens none. See
/// `docs/input-actions.md`.
#[derive(Debug, Default)]
pub(super) struct Confirmations {
    /// The question that waits for a named choice, while one is open.
    open: Option<OpenQuestion>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum YesNo {
    Yes,
    No,
}

/// One open confirmation and the action that waits for it.
///
/// The generic dialog owns bounded content, safe focus, and every answer rule.
/// The private action stays beside it so an answer can never name editor work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Confirmation {
    pub(super) face: QuestionFace<YesNo>,
    pub(super) action: ConfirmedAction,
}

pub(super) const YES_NO: Answers<YesNo> = Answers {
    keys: &[('y', YesNo::Yes), ('n', YesNo::No)],
    safe: YesNo::No,
};

impl Confirmation {
    #[cfg(test)]
    pub(super) fn question(&self) -> &str {
        self.face
            .dialog()
            .expect("a confirmation always holds a dialog")
            .question()
    }

    #[cfg(test)]
    pub(super) fn focused_answer(&self) -> YesNo {
        *self
            .face
            .dialog()
            .expect("a confirmation always holds a dialog")
            .focused_identity()
    }
}

/// The one question that waits for a named choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OpenQuestion {
    /// A yes or no question before an action destroys data.
    Confirm(Confirmation),
    /// The question about one crash-recovery record.
    Recovery(RecoveryQuestion),
}

impl OpenQuestion {
    pub(crate) fn render(
        &self,
        target: &mut CellBuffer,
        editor: Rect,
        body: Rect,
        styles: DialogStyles,
        rows_style: Style,
    ) {
        match self {
            Self::Confirm(confirmation) => {
                confirmation
                    .face
                    .render(target, editor, body, styles, rows_style);
            }
            Self::Recovery(question) => {
                question
                    .face
                    .render(target, editor, body, styles, rows_style);
            }
        }
    }

    pub(super) fn invalidate(&self) {
        match self {
            Self::Confirm(confirmation) => confirmation.face.invalidate(),
            Self::Recovery(question) => question.face.invalidate(),
        }
    }

    pub(super) fn awaits_frame(&self) -> bool {
        match self {
            Self::Confirm(confirmation) => confirmation.face.awaits_frame(),
            Self::Recovery(question) => question.face.awaits_frame(),
        }
    }

    #[cfg(test)]
    pub(super) fn confirmation(&self) -> &Confirmation {
        match self {
            Self::Confirm(confirmation) => confirmation,
            Self::Recovery(_) => panic!("the open question asks about a recovery record"),
        }
    }

    #[cfg(test)]
    pub(super) fn placement(&self) -> Option<kvim_ui::DialogPlacement<YesNo>> {
        self.confirmation().face.placement()
    }

    #[cfg(test)]
    pub(crate) fn question(&self) -> &str {
        self.confirmation().question()
    }

    #[cfg(test)]
    pub(super) fn focused_answer(&self) -> YesNo {
        self.confirmation().focused_answer()
    }
}

/// The outcome of one request to open a confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConfirmationRequest {
    /// The confirmation opened and waits for a named choice.
    Opened,
    /// Another confirmation waits already, so the editor opened none.
    Refused,
}

/// What a confirmation needs from the coordinator.
///
/// The unit closes its question and returns the action of the answer, because
/// the action changes state of other parts (D-039).
#[derive(Debug)]
#[must_use]
pub(super) enum ConfirmEffect {
    /// The open question changed, so the input context changed.
    ContextChanged,
    /// The answer was yes: perform the action.
    Perform(ConfirmedAction),
    /// The answer was no: the action destroys nothing, and waiting work goes on.
    Declined(ConfirmedAction),
    /// The answer belongs to the question about a recovery record.
    Recovery(QuestionInput<RecoveryDecision>),
}

impl Confirmations {
    /// The open question, while one waits.
    pub(super) fn question(&self) -> Option<&OpenQuestion> {
        self.open.as_ref()
    }

    /// Reports whether a question waits for its answer.
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The action of the open yes-or-no question.
    pub(super) fn action(&self) -> Option<&ConfirmedAction> {
        match &self.open {
            Some(OpenQuestion::Confirm(confirmation)) => Some(&confirmation.action),
            _ => None,
        }
    }

    /// The open question about a recovery record.
    pub(super) fn recovery_question(&self) -> Option<&RecoveryQuestion> {
        match &self.open {
            Some(OpenQuestion::Recovery(question)) => Some(question),
            _ => None,
        }
    }

    /// Opens the question about one recovery record, while no question waits.
    pub(super) fn ask_recovery(&mut self, question: RecoveryQuestion) {
        debug_assert!(self.open.is_none(), "one question waits at a time");
        self.open = Some(OpenQuestion::Recovery(question));
    }

    /// Closes the question about a recovery record and returns it.
    pub(super) fn take_recovery(&mut self) -> Option<RecoveryQuestion> {
        match self.open.take() {
            Some(OpenQuestion::Recovery(question)) => Some(question),
            other => {
                self.open = other;
                None
            }
        }
    }

    /// Drops the open question without an answer.
    pub(super) fn close(&mut self) {
        self.open = None;
    }

    /// Makes the open question wait for the next frame that shows it.
    pub(super) fn invalidate(&self) {
        if let Some(question) = &self.open {
            question.invalidate();
        }
    }

    /// Opens one confirmation, unless another question waits.
    ///
    /// The caller refreshes the input context after [`ConfirmationRequest::Opened`].
    pub(super) fn open_question(
        &mut self,
        question: impl Into<String>,
        action: ConfirmedAction,
    ) -> ConfirmationRequest {
        if self.open.is_some() {
            return ConfirmationRequest::Refused;
        }
        let question: String = question.into();
        // The question of a changed file names its answers itself.
        let text = match action {
            ConfirmedAction::OverwriteChanged { .. } => question.clone(),
            _ => format!("{question} (y/n)"),
        };
        let dialog = Dialog::new(
            question,
            iter::empty::<String>(),
            [
                DialogChoice::new(YesNo::Yes, "Yes").with_direct_key('y'),
                DialogChoice::new(YesNo::No, "No").with_direct_key('n'),
            ],
            YesNo::No,
            YesNo::No,
        )
        .expect("Kvim's fixed yes/no dialog meets every published bound")
        .with_icon('⚠')
        .expect("the warning sign occupies one terminal cell");
        self.open = Some(OpenQuestion::Confirm(Confirmation {
            face: QuestionFace::new(Some(dialog), text, YES_NO),
            action,
        }));
        ConfirmationRequest::Opened
    }

    /// Reports whether the open question waits for the frame that shows it.
    pub(super) fn question_awaits_frame(&self) -> bool {
        self.open.as_ref().is_some_and(OpenQuestion::awaits_frame)
    }

    /// Drives one portable key through the generic dialog.
    pub(super) fn key(&mut self, key: DialogKey) -> Step<ConfirmEffect> {
        if let Some(OpenQuestion::Confirm(confirmation)) = &self.open
            && matches!(
                confirmation.action,
                ConfirmedAction::OverwriteChanged { .. }
            )
        {
            // The answer writes over work of another program, so it follows
            // Neovim: only `y` writes, and no focus and no `Enter` answers.
            if !confirmation.face.is_visible() {
                return Step::done(Redraw::Skipped);
            }
            return match key {
                DialogKey::Char('y' | 'Y') => self.answer(YesNo::Yes),
                DialogKey::Char('n' | 'N') | DialogKey::Esc | DialogKey::CtrlC => {
                    self.answer(YesNo::No)
                }
                _ => Step::done(Redraw::Skipped),
            };
        }
        let input = match self.open.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.key(key),
            Some(OpenQuestion::Recovery(question)) => {
                return Step::recovery(question.face.key(key));
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Step::done(Redraw::Skipped);
            }
        };
        self.apply_input(input)
    }

    /// Drives one portable pointer event through the last rendered placement.
    pub(super) fn pointer(&mut self, event: DialogPointerEvent) -> Step<ConfirmEffect> {
        let input = match self.open.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.pointer(event),
            Some(OpenQuestion::Recovery(question)) => {
                return Step::recovery(question.face.pointer(event));
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Step::done(Redraw::Skipped);
            }
        };
        self.apply_input(input)
    }

    fn apply_input(&mut self, input: QuestionInput<YesNo>) -> Step<ConfirmEffect> {
        match input {
            QuestionInput::Answered(answer) => self.answer(answer),
            QuestionInput::Moved => Step::done(Redraw::Needed),
            QuestionInput::Ignored => Step::done(Redraw::Skipped),
        }
    }

    /// Closes the open confirmation and returns its action as an effect.
    pub(super) fn answer(&mut self, answer: YesNo) -> Step<ConfirmEffect> {
        let Some(OpenQuestion::Confirm(confirmation)) = self.open.take() else {
            debug_assert!(false, "an answer requires one open confirmation");
            return Step::done(Redraw::Skipped);
        };
        let mut effects = Effects::one(ConfirmEffect::ContextChanged);
        effects.push(match answer {
            YesNo::Yes => ConfirmEffect::Perform(confirmation.action),
            YesNo::No => ConfirmEffect::Declined(confirmation.action),
        });
        Step {
            redraw: Redraw::Needed,
            effects,
        }
    }

    /// Reports whether the open question follows the result of a file
    /// operation, so held input never answers it and nothing starts before the
    /// answer.
    pub(super) fn asks_about_result(&self) -> bool {
        matches!(
            &self.open,
            Some(OpenQuestion::Confirm(Confirmation {
                action: ConfirmedAction::OverwriteChanged { .. }
                    | ConfirmedAction::Overwrite { .. },
                ..
            }))
        )
    }

    /// Drops the question about a recovery record; its record stays undecided.
    pub(super) fn drop_recovery(&mut self) {
        if matches!(self.open, Some(OpenQuestion::Recovery(_))) {
            self.open = None;
        }
    }
}

impl Step<ConfirmEffect> {
    /// The step of an input that belongs to the recovery question.
    fn recovery(input: QuestionInput<RecoveryDecision>) -> Self {
        Self {
            redraw: Redraw::Skipped,
            effects: Effects::one(ConfirmEffect::Recovery(input)),
        }
    }
}

#[cfg(test)]
#[path = "confirm_tests.rs"]
mod tests;
