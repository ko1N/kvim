//! The `impl Session` part of the confirmation unit: the host entry points,
//! the delegates, and the applier of [`ConfirmEffect`] (D-039).

use kvim_ui::{DialogKey, DialogPointerEvent};
use kvim_workspace::{BufferId, FileIdentity};

use super::super::Session;
use super::super::confirm::{ConfirmEffect, ConfirmationRequest, ConfirmedAction, YesNo};
use super::super::file_ops::reload::UnsavedText;
use super::super::file_ops::save::{FormatBeforeSave, SaveAllRun, SaveGoal, SaveRun};
use super::super::types::Redraw;
use crate::language::AfterSave;

#[cfg(test)]
use super::super::messages::MessageLevel;
use super::super::messages::failure_text;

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
        let request = self.confirmation.open_question(question, action);
        if request == ConfirmationRequest::Opened {
            self.sync_context();
        }
        request
    }

    /// Reports whether the open question waits for the frame that shows it.
    ///
    /// Input that the shell reads before that frame cannot answer it.
    pub(crate) fn question_awaits_frame(&self) -> bool {
        self.confirmation.question_awaits_frame()
    }

    /// Drives one portable key through the generic dialog.
    pub(in crate::session) fn drive_confirmation_key(&mut self, key: DialogKey) -> Redraw {
        let step = self.confirmation.key(key);
        self.apply_confirm_step(step)
    }

    /// Drives one portable pointer event through the last rendered placement.
    pub(in crate::session) fn drive_confirmation_pointer(
        &mut self,
        event: DialogPointerEvent,
    ) -> Redraw {
        let step = self.confirmation.pointer(event);
        self.apply_confirm_step(step)
    }

    /// Closes the open confirmation and runs only its affirmative action.
    pub(in crate::session) fn answer_confirmation(&mut self, answer: YesNo) -> Redraw {
        let step = self.confirmation.answer(answer);
        self.apply_confirm_step(step)
    }

    /// Reports whether the open question follows the result of a file
    /// operation, so held input never answers it and nothing starts before the
    /// answer.
    pub(in crate::session) fn asks_about_result(&self) -> bool {
        self.confirmation.asks_about_result()
    }

    fn apply_confirm_step(&mut self, step: super::super::effect::Step<ConfirmEffect>) -> Redraw {
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            redraw = redraw.or(self.apply_confirm_effect(effect));
        }
        redraw
    }

    /// Applies one effect of the confirmation unit at once.
    fn apply_confirm_effect(&mut self, effect: ConfirmEffect) -> Redraw {
        match effect {
            ConfirmEffect::ContextChanged => {
                self.sync_context();
                Redraw::Skipped
            }
            ConfirmEffect::Recovery(input) => self.answer_recovery(input),
            // The writes that waited for the change still run.
            ConfirmEffect::Declined(ConfirmedAction::Overwrite { .. }) => {
                self.start_waiting().or(Redraw::Needed)
            }
            ConfirmEffect::Declined(ConfirmedAction::OverwriteChanged {
                buffer,
                then,
                run,
                ..
            }) => {
                let redraw = self.keep_changed_file(buffer, then, run);
                // The operations that waited for this save run now.
                self.start_waiting().or(redraw).or(Redraw::Needed)
            }
            ConfirmEffect::Declined(_) => Redraw::Needed,
            ConfirmEffect::Perform(ConfirmedAction::OverwriteChanged {
                buffer,
                found,
                then,
                format,
                run,
            }) => {
                let redraw =
                    self.start_buffer_save(buffer, then, format, run, SaveGoal::Approved(found));
                self.start_waiting().or(redraw).or(Redraw::Needed)
            }
            ConfirmEffect::Perform(action) => self.perform_confirmed(action).or(Redraw::Needed),
        }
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
    pub(in crate::session) fn ask_overwrite_changed(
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
        self.confirmation.drop_recovery();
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
    pub(in crate::session) fn ask_confirmation(
        &mut self,
        question: String,
        action: ConfirmedAction,
    ) -> Redraw {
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
