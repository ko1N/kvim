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

use super::Session;
use super::file_ops::reload::UnsavedText;
use super::file_ops::save::{FormatBeforeSave, SaveAllRun, SaveGoal, SaveRun};
use super::question::{Answers, QuestionFace, QuestionInput};
use super::recovery_question::RecoveryQuestion;
use super::types::Redraw;
use crate::language::AfterSave;
use crate::tree::TreeChange;

#[cfg(test)]
use super::messages::MessageLevel;
use super::messages::failure_text;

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
    pub(super) open: Option<OpenQuestion>,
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
    face: QuestionFace<YesNo>,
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
    fn focused_answer(&self) -> YesNo {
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

    fn awaits_frame(&self) -> bool {
        match self {
            Self::Confirm(confirmation) => confirmation.face.awaits_frame(),
            Self::Recovery(question) => question.face.awaits_frame(),
        }
    }

    #[cfg(test)]
    fn confirmation(&self) -> &Confirmation {
        match self {
            Self::Confirm(confirmation) => confirmation,
            Self::Recovery(_) => panic!("the open question asks about a recovery record"),
        }
    }

    #[cfg(test)]
    fn placement(&self) -> Option<kvim_ui::DialogPlacement<YesNo>> {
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

impl Session {
    /// Opens one confirmation and moves input to it.
    ///
    /// The confirmation returns input to the owner that held it, exactly as a
    /// prompt does, so a question of the file-tree sidebar returns the keys to
    /// the sidebar, and a question over an open prompt returns them to that
    /// prompt. At most one question waits, so a request while another one waits
    /// opens nothing and changes nothing.
    pub(crate) fn open_confirmation(
        &mut self,
        question: impl Into<String>,
        action: ConfirmedAction,
    ) -> ConfirmationRequest {
        if self.confirmation.open.is_some() {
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
        self.confirmation.open = Some(OpenQuestion::Confirm(Confirmation {
            face: QuestionFace::new(Some(dialog), text, YES_NO),
            action,
        }));
        self.sync_context();
        ConfirmationRequest::Opened
    }

    /// Reports whether the open question waits for the frame that shows it.
    ///
    /// Input that the shell reads before that frame cannot answer it.
    pub(crate) fn question_awaits_frame(&self) -> bool {
        self.confirmation
            .open
            .as_ref()
            .is_some_and(OpenQuestion::awaits_frame)
    }

    /// Drives one portable key through the generic dialog.
    pub(super) fn drive_confirmation_key(&mut self, key: DialogKey) -> Redraw {
        if let Some(OpenQuestion::Confirm(confirmation)) = &self.confirmation.open
            && matches!(
                confirmation.action,
                ConfirmedAction::OverwriteChanged { .. }
            )
        {
            // The answer writes over work of another program, so it follows
            // Neovim: only `y` writes, and no focus and no `Enter` answers.
            if !confirmation.face.is_visible() {
                return Redraw::Skipped;
            }
            return match key {
                DialogKey::Char('y' | 'Y') => self.answer_confirmation(YesNo::Yes),
                DialogKey::Char('n' | 'N') | DialogKey::Esc | DialogKey::CtrlC => {
                    self.answer_confirmation(YesNo::No)
                }
                _ => Redraw::Skipped,
            };
        }
        let input = match self.confirmation.open.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.key(key),
            Some(OpenQuestion::Recovery(question)) => {
                let input = question.face.key(key);
                return self.answer_recovery(input);
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Redraw::Skipped;
            }
        };
        self.apply_confirmation_input(input)
    }

    fn apply_confirmation_input(&mut self, input: QuestionInput<YesNo>) -> Redraw {
        match input {
            QuestionInput::Answered(answer) => self.answer_confirmation(answer),
            QuestionInput::Moved => Redraw::Needed,
            QuestionInput::Ignored => Redraw::Skipped,
        }
    }

    /// Drives one portable pointer event through the last rendered placement.
    pub(super) fn drive_confirmation_pointer(&mut self, event: DialogPointerEvent) -> Redraw {
        let input = match self.confirmation.open.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.pointer(event),
            Some(OpenQuestion::Recovery(question)) => {
                let input = question.face.pointer(event);
                return self.answer_recovery(input);
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Redraw::Skipped;
            }
        };
        self.apply_confirmation_input(input)
    }

    /// Closes the open confirmation and runs only its affirmative action.
    pub(super) fn answer_confirmation(&mut self, answer: YesNo) -> Redraw {
        let Some(OpenQuestion::Confirm(confirmation)) = self.confirmation.open.take() else {
            debug_assert!(false, "an answer requires one open confirmation");
            return Redraw::Skipped;
        };
        self.sync_context();
        match (answer, confirmation.action) {
            // The writes that waited for the change still run.
            (YesNo::No, ConfirmedAction::Overwrite { .. }) => {
                self.start_waiting().or(Redraw::Needed)
            }
            (
                answer,
                ConfirmedAction::OverwriteChanged {
                    buffer,
                    found,
                    then,
                    format,
                    run,
                },
            ) => {
                let redraw = match answer {
                    YesNo::Yes => {
                        self.start_buffer_save(buffer, then, format, run, SaveGoal::Approved(found))
                    }
                    YesNo::No => self.keep_changed_file(buffer, then, run),
                };
                // The operations that waited for this save run now.
                self.start_waiting().or(redraw).or(Redraw::Needed)
            }
            (YesNo::No, _) => Redraw::Needed,
            (YesNo::Yes, action) => self.perform_confirmed(action).or(Redraw::Needed),
        }
    }

    /// Reports whether the open question follows the result of a file
    /// operation, so held input never answers it and nothing starts before the
    /// answer.
    pub(super) fn asks_about_result(&self) -> bool {
        matches!(
            &self.confirmation.open,
            Some(OpenQuestion::Confirm(Confirmation {
                action: ConfirmedAction::OverwriteChanged { .. }
                    | ConfirmedAction::Overwrite { .. },
                ..
            }))
        )
    }

    /// Continues after a save that leaves a changed file as it is.
    ///
    /// A closing save then acts as `:q`, as Neovim does, and a write of every
    /// modified buffer goes on with the next buffer.
    fn keep_changed_file(
        &mut self,
        buffer: BufferId,
        then: AfterSave,
        run: Option<SaveAllRun>,
    ) -> Redraw {
        if let Some(run) = run {
            return self.advance_save_all(run, SaveRun::Kept);
        }
        match then {
            AfterSave::Stay => Redraw::Needed,
            AfterSave::CloseWindow(window) => self.close_saved_window(window, buffer),
        }
    }

    /// Asks before a save replaces a file that changed on disk (D-009).
    pub(super) fn ask_overwrite_changed(
        &mut self,
        buffer: BufferId,
        found: FileIdentity,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
    ) -> Redraw {
        let Some(name) = self.buffers.get(buffer).map(|file| file.name().to_owned()) else {
            return Redraw::Skipped;
        };
        // The record of a recovery question stays undecided, so kvim asks
        // about it again after this answer.
        if matches!(self.confirmation.open, Some(OpenQuestion::Recovery(_))) {
            self.confirmation.open = None;
        }
        // A half-typed key sequence ends here, so it cannot run after the
        // answer.
        let _ = self.resolver.cancel();
        let action = ConfirmedAction::OverwriteChanged {
            buffer,
            found,
            then,
            format,
            run: run.clone(),
        };
        let question = format!("{name} changed on disk. Overwrite it? (y/n)");
        if self.open_confirmation(question, action) == ConfirmationRequest::Opened {
            return Redraw::Needed;
        }
        // Another question owns the keys, so kvim keeps the file.
        self.fail_save(
            format!(
                "{}; use :w! to overwrite it",
                failure_text("save", "the file changed on disk", &name)
            ),
            run,
        )
    }

    /// Opens one question of an action that destroys data.
    ///
    /// Every question of this entry point follows a key that the user pressed,
    /// and an open question owns every key, so no second question can reach this
    /// point. A refusal therefore names a defect, and it destroys nothing. The
    /// overwrite question follows a worker result instead, so it opens the
    /// confirmation directly and handles the refusal itself.
    pub(super) fn ask_confirmation(&mut self, question: String, action: ConfirmedAction) -> Redraw {
        match self.open_confirmation(question, action) {
            ConfirmationRequest::Opened => {}
            ConfirmationRequest::Refused => debug_assert!(
                false,
                "the resolver hands every key to the open confirmation"
            ),
        }
        Redraw::Needed
    }

    /// Performs the action that one confirmed question named.
    fn perform_confirmed(&mut self, action: ConfirmedAction) -> Redraw {
        match action {
            // The tree stages the removal here, not when the question opened,
            // so a watcher event that dropped the entry meanwhile refuses it.
            ConfirmedAction::DeleteEntries { entries } => {
                let staged = self.sidebar.tree.stage_delete(entries);
                self.start_tree_mutation(staged)
            }
            // The worker stages the operation again here, so a destination
            // that changed while the question waited refuses the overwrite.
            ConfirmedAction::Overwrite {
                change,
                destinations,
            } => self.start_tree_overwrite(change, destinations),
            // The reload names its buffer, so it reads the file of the buffer
            // that the question named, never of the focused window.
            ConfirmedAction::DiscardOnReload { buffer } => {
                self.reload_buffer(buffer, UnsavedText::Discard)
            }
            ConfirmedAction::OverwriteChanged { .. } => {
                debug_assert!(
                    false,
                    "the answer handles the question about a changed file"
                );
                Redraw::Skipped
            }
            #[cfg(test)]
            ConfirmedAction::Report => {
                self.set_message("the confirmation reached its action", MessageLevel::Info);
                Redraw::Needed
            }
        }
    }
}

#[cfg(test)]
#[path = "confirm_tests.rs"]
mod tests;
