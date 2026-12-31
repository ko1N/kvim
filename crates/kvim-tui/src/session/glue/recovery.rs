//! The `impl Session` part of the recovery lanes (D-039).
//!
//! The host entry points of the lanes, the delegates that other files call, and
//! the applier of [`RecoveryEffect`]. The question and the decision of a record
//! still live here until their step converts them.

use std::error::Error;
use std::io;
use std::mem;

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_input::Mode;
use kvim_workspace::{
    BufferId, FileBuffer, OpenedRecovery, Protection, RecoveryRecord, RecoveryRefusal, RecoveryScan,
};
use std::path::PathBuf;

use super::super::analysis::BufferAnalysis;
use super::super::confirm::OpenQuestion;
use super::super::effect::Step as EffectStep;
use super::super::question::QuestionInput;
use super::super::recovery::{
    Ask, Candidate, Deciding, JOB_RECOVERY, Lane, Listing, RecoveryCheckpoint,
    RecoveryCheckpointResult, RecoveryCx, RecoveryDecision, RecoveryDecisionError, RecoveryEffect,
    RecoveryIdentity, RecoveryLane, RecoveryOutcome, RecoveryRefused, RecoveryState,
    RecoveryStatus, RecoverySubmissionFailure, Step, record_error, status_of, warn_unprotected,
};
use super::super::recovery_question::RecoveryQuestion;
use super::super::{MessageLevel, Redraw, RunState, Session};
use crate::embed::{EditorAccess, EditorEvent};
use kvim_workspace::RecoveryHandle;

impl Session {
    /// Builds the context that the recovery lanes work in.
    fn recovery_parts(&mut self) -> (&mut RecoveryState, RecoveryCx<'_>) {
        (
            &mut self.recovery,
            RecoveryCx {
                env: &self.env,
                buffers: &self.buffers,
                out: &mut self.out,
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

    /// Moves the undecided records of a renamed file that no buffer holds.
    pub(in crate::session) fn queue_recovery_move(&mut self, from: PathBuf, to: PathBuf) {
        self.recovery.queue_move(from, to, &self.env);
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
        self.recovery.keeps_record(buffer, &self.env, &self.buffers)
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
        let step = self.recovery.refuse(checkpoint, failure, &mut self.out);
        self.finish_recovery_step(step)
    }

    /// Retains the newest step after an accepted runtime job fails.
    #[must_use]
    pub(crate) fn fail_recovery_checkpoint(
        &mut self,
        key: RecoveryLane,
        reason: &'static str,
    ) -> Redraw {
        let step = self.recovery.fail(key, reason, &mut self.out);
        self.finish_recovery_step(step)
    }

    /// Applies the effects of a refusal or a failure.
    fn finish_recovery_step(&mut self, step: EffectStep<RecoveryEffect>) -> Redraw {
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            redraw = redraw.or(self.apply_recovery_effect(effect));
        }
        redraw
    }

    /// Applies one effect of the recovery lanes at once.
    fn apply_recovery_effect(&mut self, effect: RecoveryEffect) -> Redraw {
        match effect {
            RecoveryEffect::Scanned { buffer, scan } => self.finish_recover(buffer, scan),
            RecoveryEffect::Decided { deciding, outcome } => match outcome {
                Some(outcome) => self.finish_decision(deciding, outcome),
                // The record did not move to the path of the buffer.
                None => {
                    self.settle_decision(&deciding.identity, Err(RecoveryRefused::Failed));
                    Redraw::Needed
                }
            },
            RecoveryEffect::DecisionFailed(identity) => {
                self.settle_decision(&identity, Err(RecoveryRefused::Failed));
                self.out.reduction.events.request_redraw();
                Redraw::Needed
            }
        }
    }

    pub(in crate::session) fn record_recovery_error(&mut self, error: &dyn Error) {
        record_error(&mut self.out, error);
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
        let Some(opened) = opened else {
            return false;
        };
        let OpenedRecovery { handle, scan } = *opened;
        self.recovery
            .lanes
            .insert(RecoveryLane::Buffer(buffer), Lane::new(handle));
        match scan {
            Ok(scan) => self.publish_scan(buffer, scan),
            Err(error) => {
                // A later write claims again and reports its own failure.
                self.record_recovery_error(&error);
                false
            }
        }
    }

    /// Lists the records that one scan of a loaded buffer found, and lets the
    /// buffer ask about them.
    ///
    /// A record that was listed before keeps its identity. Returns whether a
    /// recovery message took the message line.
    fn publish_scan(&mut self, buffer: BufferId, scan: RecoveryScan) -> bool {
        let Some(file) = self.buffers.get(buffer) else {
            return false;
        };
        let name = file.name().to_owned();
        // An editor that asks itself announces no candidate to its host.
        let announce = !self.env.presentation.recovery_question_embedded();
        let mut before = self
            .recovery
            .candidates
            .remove(&buffer)
            .map_or_else(Vec::new, |listing| listing.records);
        let mut records: Vec<Candidate> = scan
            .undecided
            .into_iter()
            .map(|listed| {
                match before
                    .iter()
                    .position(|candidate| candidate.listed == listed)
                {
                    Some(at) => Candidate {
                        event_pending: announce,
                        ..before.swap_remove(at)
                    },
                    None => {
                        self.recovery.listed += 1;
                        Candidate {
                            serial: self.recovery.listed,
                            listed,
                            event_pending: announce,
                            deciding: None,
                        }
                    }
                }
            })
            .collect();
        // A decision that still runs owns an event slot, so its record stays.
        records.extend(
            before
                .into_iter()
                .filter(|candidate| candidate.deciding.is_some()),
        );
        if !records.is_empty() {
            self.recovery.candidates.insert(
                buffer,
                Listing {
                    ask: Ask::Due {
                        total: records.len(),
                    },
                    records,
                },
            );
            self.publish_pending_recovery_events();
        }
        let mut reported = false;
        if scan.open_elsewhere {
            self.set_message(
                format!("{name} is open in another kvim process"),
                MessageLevel::Warning,
            );
            reported = true;
        }
        if scan.protection == Protection::Unprotected
            && let Some(lane) = self.recovery.lanes.get_mut(&RecoveryLane::Buffer(buffer))
            && !mem::replace(&mut lane.warned, true)
        {
            warn_unprotected(&mut self.out, &name);
            reported = true;
        }
        reported
    }

    /// Reads the records of the active file again, for `:recover`.
    pub(in crate::session) fn recover_active(&mut self) -> Redraw {
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let (true, Some(state_directory), Some(target)) = (
            self.env.settings.files.recovery_enabled && self.env.access != EditorAccess::ViewOnly,
            self.recovery.state_directory.as_ref(),
            file.target(),
        ) else {
            let message = format!("{} holds no recovery record", file.name());
            self.set_message(message, MessageLevel::Info);
            return Redraw::Needed;
        };
        let target = target.as_path().to_path_buf();
        self.recovery
            .lanes
            .entry(RecoveryLane::Buffer(buffer))
            .or_insert_with(|| {
                Lane::new(RecoveryHandle::new(state_directory.clone(), target.clone()))
            })
            .request(Step {
                scan: Some(self.env.settings.files.recovery_max_bytes),
                ..Step::keep(target)
            });
        Redraw::Needed
    }

    /// Publishes what the scan of `:recover` found.
    fn finish_recover(&mut self, buffer: BufferId, scan: io::Result<RecoveryScan>) -> Redraw {
        let scan = match scan {
            Ok(scan) => scan,
            Err(error) => {
                self.record_recovery_error(&error);
                return Redraw::Skipped;
            }
        };
        let none = scan.undecided.is_empty() && !scan.open_elsewhere;
        self.publish_scan(buffer, scan);
        if none && let Some(file) = self.buffers.get(buffer) {
            let message = format!("{} holds no recovery record", file.name());
            self.set_message(message, MessageLevel::Info);
        }
        Redraw::Needed
    }

    /// Opens, keeps, or closes the recovery question, so that it matches the
    /// focused buffer and the window.
    ///
    /// The caller runs this after each transition. The question waits while
    /// another owner holds the keys, while the user is inside a key sequence or
    /// a mode, and while older input waits (D-017).
    pub(crate) fn reconcile_recovery_question(&mut self) -> Redraw {
        let mut redraw = Redraw::Skipped;
        match &self.confirmation.open {
            Some(OpenQuestion::Confirm(_)) => return redraw,
            Some(OpenQuestion::Recovery(question)) => {
                let identity = question.identity();
                if identity.buffer == self.active() && self.recovery.asks_about(identity) {
                    return redraw;
                }
                self.confirmation.open = None;
                self.sync_context();
                redraw = Redraw::Needed;
            }
            None => {}
        }
        let free = self.env.presentation.recovery_question_embedded()
            && self.run == RunState::Running
            && self.prompt.line.is_none()
            && self.picker.open.is_none()
            && !self.sidebar_has_focus()
            && self.editing.mode() == Mode::Normal
            && self.resolver.snapshot().phases.is_idle()
            && !self.holds_input()
            && !self.replays_input();
        if free && let Some(question) = self.next_recovery_question() {
            self.confirmation.open = Some(OpenQuestion::Recovery(question));
            self.sync_context();
            redraw = Redraw::Needed;
        }
        self.note_redraw(redraw);
        redraw
    }

    /// Returns the question about the newest record of the focused buffer.
    fn next_recovery_question(&self) -> Option<RecoveryQuestion> {
        let listing = self.recovery.candidates.get(&self.active())?;
        let Ask::Due { total } = listing.ask else {
            return None;
        };
        let position = total.saturating_sub(listing.records.len()) + 1;
        let first = listing.records.first()?;
        let file = self.buffers.get(self.active())?;
        let identity = RecoveryIdentity {
            instance: self.env.instance,
            buffer: self.active(),
            serial: first.serial,
            path: file.target()?.location(),
        };
        self.recovery.asks_about(&identity).then(|| {
            RecoveryQuestion::new(
                identity,
                file.name(),
                status_of(file, &first.listed),
                position,
                total,
            )
        })
    }

    fn stop_asking(&mut self, buffer: BufferId) {
        if let Some(listing) = self.recovery.candidates.get_mut(&buffer) {
            listing.ask = Ask::Done;
        }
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
        let Some(OpenQuestion::Recovery(question)) = self.confirmation.open.take() else {
            debug_assert!(false, "a recovery answer requires the open question");
            return Redraw::Skipped;
        };
        self.sync_context();
        if let Err(error) = self.decide_recovery(question.identity(), decision) {
            self.stop_asking(question.identity().buffer);
            self.report_unchanged_record(question.identity());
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
        if identity.instance != self.env.instance {
            return Err(RecoveryDecisionError::WrongInstance);
        }
        let listing = self
            .recovery
            .candidates
            .get_mut(&identity.buffer)
            .ok_or(RecoveryDecisionError::Stale)?;
        let list = &mut listing.records;
        if list.iter().any(|candidate| candidate.deciding.is_some()) {
            return Err(RecoveryDecisionError::Busy);
        }
        let candidate = list
            .iter_mut()
            .find(|candidate| candidate.serial == identity.serial)
            .ok_or(RecoveryDecisionError::Stale)?;
        let target = self
            .buffers
            .get(identity.buffer)
            .and_then(FileBuffer::target)
            .ok_or(RecoveryDecisionError::Stale)?;
        let lane = self
            .recovery
            .lanes
            .get_mut(&RecoveryLane::Buffer(identity.buffer))
            .ok_or(RecoveryDecisionError::Stale)?;
        let slot = self.out.reduction.events.reserve();
        // A decision ends the question of this buffer. A successful discard
        // asks again about the next record.
        listing.ask = match listing.ask {
            Ask::Due { total } if decision == RecoveryDecision::Discard => {
                Ask::Discarding { total }
            }
            Ask::Due { .. } | Ask::Discarding { .. } | Ask::Done => Ask::Done,
        };
        if decision == RecoveryDecision::Defer {
            self.out.reduction.events.commit(
                slot,
                EditorEvent::RecoveryDecided {
                    identity: identity.clone(),
                    outcome: Ok(RecoveryOutcome::Deferred),
                },
            );
            let name = self.recovery_name(identity);
            self.set_message(
                format!("the recovery record of {name} is kept; use :recover to decide"),
                MessageLevel::Info,
            );
            self.out.reduction.events.request_redraw();
            return Ok(());
        }
        candidate.deciding = Some(slot);
        lane.request(Step {
            decision: Some(Deciding {
                identity: identity.clone(),
                kind: decision,
                listed: candidate.listed.clone(),
            }),
            ..Step::keep(target.as_path().to_path_buf())
        });
        Ok(())
    }

    fn finish_decision(
        &mut self,
        deciding: Deciding,
        outcome: Result<(), RecoveryRefusal>,
    ) -> Redraw {
        let buffer = deciding.identity.buffer;
        let name = self.recovery_name(&deciding.identity);
        let discarded = outcome.is_ok() && deciding.kind == RecoveryDecision::Discard;
        let outcome = match outcome {
            Ok(()) if deciding.kind == RecoveryDecision::Discard => {
                self.set_message(
                    format!("the recovery record of {name} was discarded"),
                    MessageLevel::Info,
                );
                // A name is free now, so unsaved text can have a record again.
                self.queue_recovery_checkpoint(buffer);
                Ok(RecoveryOutcome::Discarded)
            }
            Ok(()) if self.buffers.get(buffer).is_none() => Err(RecoveryRefused::BufferClosed),
            Ok(()) => {
                self.restore_recovery(buffer, deciding.listed.record());
                Ok(RecoveryOutcome::Restored)
            }
            Err(RecoveryRefusal::Held) => {
                self.set_message(
                    format!("the recovery record of {name} belongs to a running kvim process"),
                    MessageLevel::Warning,
                );
                Err(RecoveryRefused::Held)
            }
            Err(RecoveryRefusal::Gone) => {
                self.set_message(
                    format!("the recovery record of {name} no longer exists"),
                    MessageLevel::Warning,
                );
                Err(RecoveryRefused::Gone)
            }
            Err(error @ RecoveryRefusal::Failed(_)) => {
                self.record_recovery_error(&error);
                Err(RecoveryRefused::Failed)
            }
        };
        self.settle_decision(&deciding.identity, outcome);
        if let Some(listing) = self.recovery.candidates.get_mut(&buffer)
            && let Ask::Discarding { total } = listing.ask
        {
            listing.ask = if discarded {
                Ask::Due { total }
            } else {
                Ask::Done
            };
        }
        Redraw::Needed
    }

    /// Returns the file name that a message about one record shows.
    fn recovery_name(&self, identity: &RecoveryIdentity) -> String {
        match self.buffers.get(identity.buffer) {
            Some(file) => file.name().to_owned(),
            // The buffer closed while the decision ran.
            None => identity.path.as_path().display().to_string(),
        }
    }

    /// Tells the user that a decision changed nothing. The log keeps the cause.
    fn report_unchanged_record(&mut self, identity: &RecoveryIdentity) {
        let name = self.recovery_name(identity);
        self.set_message(
            format!("cannot change the recovery record of {name}; see :logs"),
            MessageLevel::Warning,
        );
    }

    /// Publishes the outcome of one decision and updates the list.
    fn settle_decision(
        &mut self,
        identity: &RecoveryIdentity,
        outcome: Result<RecoveryOutcome, RecoveryRefused>,
    ) {
        if matches!(outcome, Err(RecoveryRefused::Failed)) {
            self.report_unchanged_record(identity);
        }
        let closed = self.buffers.get(identity.buffer).is_none();
        let Some(listing) = self.recovery.candidates.get_mut(&identity.buffer) else {
            return;
        };
        let list = &mut listing.records;
        let Some(at) = list
            .iter()
            .position(|candidate| candidate.serial == identity.serial)
        else {
            return;
        };
        let Some(slot) = list[at].deciding.take() else {
            return;
        };
        // A record that another editor holds, or a failed step, can be decided
        // again.
        let gone = matches!(
            outcome,
            Ok(RecoveryOutcome::Restored | RecoveryOutcome::Discarded) | Err(RecoveryRefused::Gone)
        );
        if gone || closed {
            list.remove(at);
            // `:recover` started a new round while this decision ran, and that
            // round counted the record that leaves now.
            if let Ask::Due { total } = &mut listing.ask {
                *total -= 1;
            }
        }
        if list.is_empty() {
            self.recovery.candidates.remove(&identity.buffer);
        }
        self.out.reduction.events.commit(
            slot,
            EditorEvent::RecoveryDecided {
                identity: identity.clone(),
                outcome,
            },
        );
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
        let recovered = TextBuffer::from_text(
            record.text(),
            BufferBytesMax::new(self.env.settings.files.max_file_bytes)
                .expect("settings are realized before recovery"),
        )
        .expect("the worker listed only text inside this buffer's bound");
        // A recovered empty text holds no line, so its save writes no byte.
        let transaction = if recovered.file_content().is_empty() {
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
                "the unsaved changes of {} were restored; u brings the disk text back",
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
