//! The `impl Session` part of the recovery lanes (D-039).
//!
//! The host entry points of the lanes, the delegates that other files call, and
//! the applier of [`RecoveryEffect`], the replacement of the buffer text for a
//! restore, and the recovery question, which needs the open question, the
//! prompt, the picker, and the key owners of the coordinator.

use std::path::PathBuf;

use kvim_core::{CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_input::Mode;
use kvim_workspace::{BufferId, OpenedRecovery, RecoveryRecord};

use super::super::analysis::BufferAnalysis;
use super::super::question::QuestionInput;
use super::super::recovery::{
    JOB_RECOVERY, RecoveryCheckpoint, RecoveryCheckpointResult, RecoveryCx, RecoveryDecision,
    RecoveryDecisionError, RecoveryEffect, RecoveryIdentity, RecoveryLane, RecoveryState,
    RecoveryStatus, RecoverySubmissionFailure,
};
use super::super::{MessageLevel, Redraw, RunState, Session};

impl Session {
    /// Builds the context that the recovery lanes work in.
    pub(in crate::session) fn recovery_parts(&mut self) -> (&mut RecoveryState, RecoveryCx<'_>) {
        (
            &mut self.recovery,
            RecoveryCx {
                env: &self.env,
                buffers: &self.buffers,
                out: &mut self.out,
                large: &self.large,
            },
        )
    }

    /// Queues the record change that the current buffer text needs: its
    /// checkpoint while it is modified, and the deletion once it is clean.
    pub(in crate::session) fn queue_recovery_checkpoint(&mut self, buffer: BufferId) {
        let (state, mut cx) = self.recovery_parts();
        state.queue_checkpoint(buffer, &mut cx);
    }

    /// Moves the records of one buffer after a rename gave it a new path.
    pub(in crate::session) fn queue_recovery_rename(&mut self, buffer: BufferId, from: PathBuf) {
        let (state, mut cx) = self.recovery_parts();
        state.queue_rename(buffer, from, &mut cx);
    }

    /// Releases the name of an open whose buffer the session does not keep.
    pub(in crate::session) fn discard_open_recovery(
        &mut self,
        opened: Option<Box<OpenedRecovery>>,
        target: PathBuf,
    ) {
        self.recovery.discard_open(opened, target);
    }

    /// Deletes the record of one buffer and releases its name, for a buffer
    /// that closes or whose changes the user discards with the editor.
    ///
    /// The undecided records stay.
    pub(in crate::session) fn close_recovery(&mut self, buffer: BufferId) {
        self.recovery.close(buffer, &self.buffers);
    }

    /// Reports whether a crash-recovery record holds the text of one modified
    /// buffer, once the queued checkpoint work ends.
    pub(in crate::session) fn keeps_recovery_record(&self, buffer: BufferId) -> bool {
        self.recovery.keeps_record(buffer, &self.buffers)
    }

    pub(crate) fn has_queued_recovery_work(&self) -> bool {
        self.recovery.has_queued_work()
    }

    pub(crate) fn has_submitted_recovery_work(&self) -> bool {
        self.recovery.has_submitted_work()
    }

    /// Takes one queued recovery job exactly once.
    pub fn take_recovery_checkpoint(&mut self) -> Option<RecoveryCheckpoint> {
        self.recovery.take(self.env.instance)
    }

    /// Applies one completed recovery job.
    #[must_use]
    pub fn apply_recovery_checkpoint(&mut self, result: RecoveryCheckpointResult) -> Redraw {
        let (state, mut cx) = self.recovery_parts();
        let Some(step) = state.apply(result, &mut cx) else {
            return Redraw::Skipped;
        };
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            redraw = redraw.or(self.apply_recovery_effect(effect));
        }
        redraw = redraw.or(self.reconcile_recovery_question());
        if redraw == Redraw::Needed {
            self.out.reduction.events.request_redraw();
        }
        redraw
    }

    /// Retains the job after a refused submission.
    #[must_use]
    pub(crate) fn refuse_recovery_checkpoint(
        &mut self,
        checkpoint: RecoveryCheckpoint,
        failure: RecoverySubmissionFailure,
    ) -> Redraw {
        let (state, mut cx) = self.recovery_parts();
        state.refuse(checkpoint, failure, &mut cx)
    }

    /// Retains the newest step after an accepted runtime job fails.
    #[must_use]
    pub(crate) fn fail_recovery_checkpoint(
        &mut self,
        key: RecoveryLane,
        reason: &'static str,
    ) -> Redraw {
        let (state, mut cx) = self.recovery_parts();
        state.fail(key, reason, &mut cx)
    }

    /// Applies one effect of the recovery state at once.
    fn apply_recovery_effect(&mut self, effect: RecoveryEffect) -> Redraw {
        match effect {
            RecoveryEffect::Restore { identity, record } if record.is_large() => {
                self.restore_large_recovery(identity, &record)
            }
            RecoveryEffect::Restore { identity, record } => {
                self.restore_recovery(identity.buffer, &record);
                let (state, mut cx) = self.recovery_parts();
                state.finish_restore(&identity, &mut cx);
                Redraw::Needed
            }
        }
    }

    /// Lists every undecided record, newest first for each file.
    pub(crate) fn recovery_candidates(&self) -> Vec<(RecoveryIdentity, RecoveryStatus)> {
        self.recovery.candidates(self.env.instance, &self.buffers)
    }

    pub(in crate::session) fn publish_pending_recovery_events(&mut self) {
        self.recovery
            .publish_pending_events(self.env.instance, &self.buffers, &mut self.out);
    }

    /// Installs the lane and the candidates of one opened buffer.
    ///
    /// Returns whether a recovery message replaces the open report.
    pub(in crate::session) fn publish_recovery(
        &mut self,
        buffer: BufferId,
        opened: Option<Box<OpenedRecovery>>,
    ) -> bool {
        let (state, mut cx) = self.recovery_parts();
        state.publish(buffer, opened, &mut cx)
    }

    /// Reads the records of the active file again, for `:recover`.
    pub(in crate::session) fn recover_active(&mut self) -> Redraw {
        let buffer = self.active();
        let (state, mut cx) = self.recovery_parts();
        state.recover(buffer, &mut cx)
    }

    /// Opens, keeps, or closes the recovery question, so that it matches the
    /// focused buffer and the window.
    ///
    /// The caller runs this after each transition. The question waits while
    /// another owner holds the keys, while the user is inside a key sequence or
    /// a mode, and while older input waits (D-017).
    pub(crate) fn reconcile_recovery_question(&mut self) -> Redraw {
        let mut redraw = Redraw::Skipped;
        if self.confirmation.action().is_some() {
            return redraw;
        }
        if let Some(question) = self.confirmation.recovery_question() {
            let identity = question.identity();
            if identity.buffer == self.active() && self.recovery.asks_about(identity) {
                return redraw;
            }
            self.confirmation.drop_recovery();
            self.sync_context();
            redraw = Redraw::Needed;
        }
        let free = self.env.presentation.recovery_question_embedded()
            && self.run == RunState::Running
            && self.prompt.line.is_none()
            && self.picker.open.is_none()
            && !self.sidebar_has_focus()
            && self.editing.mode() == Mode::Normal
            && self.resolver.snapshot().phases.is_idle()
            && !self.holds_input()
            && !self.hold.replaying();
        if free
            && let Some(question) =
                self.recovery
                    .next_question(self.active(), &self.env, &self.buffers)
        {
            self.confirmation.ask_recovery(question);
            self.sync_context();
            redraw = Redraw::Needed;
        }
        self.note_redraw(redraw);
        redraw
    }

    /// Takes the decision of the open question.
    pub(in crate::session) fn answer_recovery(
        &mut self,
        input: QuestionInput<RecoveryDecision>,
    ) -> Redraw {
        let decision = match input {
            QuestionInput::Answered(decision) => decision,
            QuestionInput::Moved => return Redraw::Needed,
            QuestionInput::Ignored => return Redraw::Skipped,
        };
        let Some(question) = self.confirmation.take_recovery() else {
            debug_assert!(false, "a recovery answer requires the open question");
            return Redraw::Skipped;
        };
        self.sync_context();
        if let Err(error) = self.decide_recovery(question.identity(), decision) {
            self.recovery.stop_asking(question.identity().buffer);
            RecoveryState::report_unchanged(&self.buffers, &mut self.out, question.identity());
            self.record_job(
                JOB_RECOVERY,
                MessageLevel::Warning,
                &format!("the decision was not accepted: {error:?}"),
            );
        }
        Redraw::Needed
    }

    /// Accepts one decision. Its outcome arrives as one
    /// [`EditorEvent::RecoveryDecided`].
    pub(crate) fn decide_recovery(
        &mut self,
        identity: &RecoveryIdentity,
        decision: RecoveryDecision,
    ) -> Result<(), RecoveryDecisionError> {
        let (state, mut cx) = self.recovery_parts();
        state.decide(identity, decision, &mut cx)
    }

    /// Replaces the buffer text with one recovered text, as one undo step.
    fn restore_recovery(&mut self, buffer: BufferId, record: &RecoveryRecord) {
        let Some(file) = self.buffers.get_mut(buffer) else {
            return;
        };
        let start = file
            .text()
            .char_position(0)
            .expect("zero is inside every text buffer");
        let end = file
            .text()
            .char_position(file.text().len_chars())
            .expect("the text length is a valid position");
        let range = CharRange::new(start, end).expect("the complete buffer range ascends");
        let recovered = TextBuffer::from_text(record.text());
        // A recovered empty text holds no line, so its save writes no byte.
        let transaction = if recovered.logical_len_bytes() == 0 {
            let last = file
                .text()
                .char_position(file.text().len_chars() - 1)
                .expect("a buffer text ends with a line feed");
            let range = CharRange::new(start, last).expect("the range ascends");
            EditTransaction::removing_every_line(start, range)
        } else {
            EditTransaction::single(start, TextChange::replace(range, recovered.to_string()))
        };
        file.text_mut()
            .apply(transaction)
            .expect("the worker listed only text inside this buffer's bound");
        self.after_restored_text(buffer, "u brings the disk text back");
    }

    /// Resets what followed the old text of a buffer whose recovered text
    /// replaced it, and takes its first checkpoint.
    pub(in crate::session) fn after_restored_text(&mut self, buffer: BufferId, note: &str) {
        let Some(file) = self.buffers.get_mut(buffer) else {
            return;
        };
        // The record may start from another file state, so the buffer merges
        // nothing until its next save or reload (D-020).
        file.forget_base();
        self.language.mark_resync(buffer);
        self.language.forget_diagnostics(buffer);
        if let Some(entry) = self.analysis.buffers.get_mut(&buffer) {
            *entry = BufferAnalysis::default();
        }
        if self
            .analysis
            .pending
            .as_ref()
            .is_some_and(|target| target.analyzes(buffer))
        {
            self.analysis.pending = None;
        }
        self.text_changed(buffer, None);
        self.queue_recovery_checkpoint(buffer);
        if let Some(file) = self.buffers.get(buffer) {
            let message = format!(
                "the unsaved changes of {} were restored; {note}",
                file.name()
            );
            self.set_message(message, MessageLevel::Warning);
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_recovery(&self) -> Option<RecoveryIdentity> {
        self.recovery_candidates()
            .into_iter()
            .map(|(identity, _)| identity)
            .find(|identity| identity.buffer == self.active())
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
