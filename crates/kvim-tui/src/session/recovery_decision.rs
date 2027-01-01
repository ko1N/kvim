//! The question and the decision of the recovery state: the listing of the
//! records that a scan found, the next question, the decision of the user, and
//! the outcome that reaches the host.
//!
//! The functions belong to [`RecoveryState`] and read the editor through a
//! [`RecoveryCx`]. A restore returns [`RecoveryEffect::Restore`], because the
//! replacement of the buffer text needs the coordinator.

use std::io;
use std::mem;

use kvim_workspace::{
    BufferId, Buffers, FileBuffer, OpenedRecovery, Protection, RecoveryBaseline, RecoveryHandle,
    RecoveryRefusal, RecoveryScan,
};

use super::effect::{Effects, Step as EffectStep};
use super::env::Env;
use super::out::Sinks;
use super::recovery::{
    Ask, Candidate, Deciding, Lane, Listing, RecoveryCx, RecoveryDecision, RecoveryDecisionError,
    RecoveryEffect, RecoveryIdentity, RecoveryLane, RecoveryOutcome, RecoveryRefused,
    RecoveryState, Step, record_error, status_of, warn_unprotected,
};
use super::recovery_question::RecoveryQuestion;
use super::{MessageLevel, Redraw};
use crate::embed::{EditorAccess, EditorEvent};

impl RecoveryState {
    /// Installs the lane and the candidates of one opened buffer.
    ///
    /// Returns whether a recovery message replaces the open report.
    pub(super) fn publish(
        &mut self,
        buffer: BufferId,
        opened: Option<Box<OpenedRecovery>>,
        cx: &mut RecoveryCx<'_>,
    ) -> bool {
        let Some(opened) = opened else {
            return false;
        };
        let OpenedRecovery { handle, scan } = *opened;
        self.lanes
            .insert(RecoveryLane::Buffer(buffer), Lane::new(handle));
        match scan {
            Ok(scan) => self.publish_scan(buffer, scan, cx),
            Err(error) => {
                // A later write claims again and reports its own failure.
                record_error(cx.out, &error);
                false
            }
        }
    }

    /// Lists the records that one scan of a loaded buffer found, and lets the
    /// buffer ask about them.
    ///
    /// A record that was listed before keeps its identity. Returns whether a
    /// recovery message took the message line.
    fn publish_scan(
        &mut self,
        buffer: BufferId,
        scan: RecoveryScan,
        cx: &mut RecoveryCx<'_>,
    ) -> bool {
        let Some(file) = cx.buffers.get(buffer) else {
            return false;
        };
        let name = file.name().to_owned();
        // An editor that asks itself announces no candidate to its host.
        let announce = !cx.env.presentation.recovery_question_embedded();
        let mut before = self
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
                        self.listed += 1;
                        Candidate {
                            serial: self.listed,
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
            self.candidates.insert(
                buffer,
                Listing {
                    ask: Ask::Due {
                        total: records.len(),
                    },
                    records,
                },
            );
            self.publish_pending_events(cx.env.instance, cx.buffers, cx.out);
        }
        let mut reported = false;
        if scan.open_elsewhere {
            cx.out.message(
                format!("{name} is open in another kvim process"),
                MessageLevel::Warning,
            );
            reported = true;
        }
        if scan.protection == Protection::Unprotected
            && let Some(lane) = self.lanes.get_mut(&RecoveryLane::Buffer(buffer))
            && !mem::replace(&mut lane.warned, true)
        {
            warn_unprotected(cx.out, &name);
            reported = true;
        }
        reported
    }

    /// Reads the records of the active file again, for `:recover`.
    pub(super) fn recover(&mut self, buffer: BufferId, cx: &mut RecoveryCx<'_>) -> Redraw {
        let Some(file) = cx.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let (true, Some(state_directory), Some(target)) = (
            cx.env.settings.files.recovery_enabled && cx.env.access != EditorAccess::ViewOnly,
            self.state_directory.as_ref(),
            file.target(),
        ) else {
            let message = format!("{} holds no recovery record", file.name());
            cx.out.message(message, MessageLevel::Info);
            return Redraw::Needed;
        };
        let target = target.as_path().to_path_buf();
        self.lanes
            .entry(RecoveryLane::Buffer(buffer))
            .or_insert_with(|| {
                Lane::new(RecoveryHandle::new(state_directory.clone(), target.clone()))
            })
            .request(Step {
                scan: true,
                ..Step::keep(target)
            });
        Redraw::Needed
    }

    /// Publishes what the scan of `:recover` found.
    pub(super) fn finish_recover(
        &mut self,
        buffer: BufferId,
        scan: io::Result<RecoveryScan>,
        cx: &mut RecoveryCx<'_>,
    ) -> Redraw {
        let scan = match scan {
            Ok(scan) => scan,
            Err(error) => {
                record_error(cx.out, &error);
                return Redraw::Skipped;
            }
        };
        let none = scan.undecided.is_empty() && !scan.open_elsewhere;
        self.publish_scan(buffer, scan, cx);
        if none && let Some(file) = cx.buffers.get(buffer) {
            let message = format!("{} holds no recovery record", file.name());
            cx.out.message(message, MessageLevel::Info);
        }
        Redraw::Needed
    }

    /// Returns the question about the newest record of the focused buffer.
    pub(super) fn next_question(
        &self,
        active: BufferId,
        env: &Env,
        buffers: &Buffers,
    ) -> Option<RecoveryQuestion> {
        let listing = self.candidates.get(&active)?;
        let Ask::Due { total } = listing.ask else {
            return None;
        };
        let position = total.saturating_sub(listing.records.len()) + 1;
        let first = listing.records.first()?;
        let file = buffers.get(active)?;
        let identity = RecoveryIdentity {
            instance: env.instance,
            buffer: active,
            serial: first.serial,
            path: file.target()?.location(),
        };
        self.asks_about(&identity).then(|| {
            RecoveryQuestion::new(
                identity,
                file.name(),
                status_of(file, &first.listed),
                position,
                total,
            )
        })
    }

    /// Ends the questions about the records of one buffer.
    pub(super) fn stop_asking(&mut self, buffer: BufferId) {
        if let Some(listing) = self.candidates.get_mut(&buffer) {
            listing.ask = Ask::Done;
        }
    }

    /// Accepts one decision. Its outcome arrives as one
    /// [`EditorEvent::RecoveryDecided`].
    pub(super) fn decide(
        &mut self,
        identity: &RecoveryIdentity,
        decision: RecoveryDecision,
        cx: &mut RecoveryCx<'_>,
    ) -> Result<(), RecoveryDecisionError> {
        if identity.instance != cx.env.instance {
            return Err(RecoveryDecisionError::WrongInstance);
        }
        let listing = self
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
        let target = cx
            .buffers
            .get(identity.buffer)
            .and_then(FileBuffer::target)
            .ok_or(RecoveryDecisionError::Stale)?;
        let lane = self
            .lanes
            .get_mut(&RecoveryLane::Buffer(identity.buffer))
            .ok_or(RecoveryDecisionError::Stale)?;
        let slot = cx.out.reduction.events.reserve();
        // A decision ends the question of this buffer. A successful discard
        // asks again about the next record.
        listing.ask = match listing.ask {
            Ask::Due { total } if decision == RecoveryDecision::Discard => {
                Ask::Discarding { total }
            }
            Ask::Due { .. } | Ask::Discarding { .. } | Ask::Done => Ask::Done,
        };
        if decision == RecoveryDecision::Defer {
            cx.out.reduction.events.commit(
                slot,
                EditorEvent::RecoveryDecided {
                    identity: identity.clone(),
                    outcome: Ok(RecoveryOutcome::Deferred),
                },
            );
            let name = file_name(cx.buffers, identity);
            cx.out.message(
                format!("the recovery record of {name} is kept; use :recover to decide"),
                MessageLevel::Info,
            );
            cx.out.reduction.events.request_redraw();
            return Ok(());
        }
        if decision == RecoveryDecision::Restore && refuses_large(candidate, identity, cx) {
            cx.out.reduction.events.commit(
                slot,
                EditorEvent::RecoveryDecided {
                    identity: identity.clone(),
                    outcome: Err(RecoveryRefused::BaselineChanged),
                },
            );
            let name = file_name(cx.buffers, identity);
            cx.out.message(
                format!(
                    "the recovery record of {name} holds changes of a large file that is gone \
                     or did not load completely; the record is kept"
                ),
                MessageLevel::Warning,
            );
            cx.out.reduction.events.request_redraw();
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

    /// Reports the file work of one decision, and asks the coordinator to
    /// replace the text when the user restores a record.
    pub(super) fn finish_decision(
        &mut self,
        deciding: Deciding,
        outcome: Result<(), RecoveryRefusal>,
        cx: &mut RecoveryCx<'_>,
    ) -> EffectStep<RecoveryEffect> {
        let buffer = deciding.identity.buffer;
        let name = file_name(cx.buffers, &deciding.identity);
        let discarded = outcome.is_ok() && deciding.kind == RecoveryDecision::Discard;
        let outcome = match outcome {
            Ok(()) if deciding.kind == RecoveryDecision::Discard => {
                cx.out.message(
                    format!("the recovery record of {name} was discarded"),
                    MessageLevel::Info,
                );
                // A name is free now, so unsaved text can have a record again.
                self.queue_checkpoint(buffer, cx);
                Ok(RecoveryOutcome::Discarded)
            }
            Ok(()) if cx.buffers.get(buffer).is_none() => Err(RecoveryRefused::BufferClosed),
            Ok(()) => {
                // The coordinator replaces the text, and `finish_restore`
                // settles the decision after that.
                return EffectStep {
                    redraw: Redraw::Needed,
                    effects: Effects::one(RecoveryEffect::Restore {
                        record: deciding.listed.record().clone(),
                        identity: deciding.identity,
                    }),
                };
            }
            Err(RecoveryRefusal::Held) => {
                cx.out.message(
                    format!("the recovery record of {name} belongs to a running kvim process"),
                    MessageLevel::Warning,
                );
                Err(RecoveryRefused::Held)
            }
            Err(RecoveryRefusal::Gone) => {
                cx.out.message(
                    format!("the recovery record of {name} no longer exists"),
                    MessageLevel::Warning,
                );
                Err(RecoveryRefused::Gone)
            }
            Err(error @ RecoveryRefusal::Failed(_)) => {
                record_error(cx.out, &error);
                Err(RecoveryRefused::Failed)
            }
        };
        self.settle(&deciding.identity, outcome, cx);
        self.end_round(buffer, discarded);
        EffectStep::done(Redraw::Needed)
    }

    /// Publishes the outcome of a restore, after the coordinator replaced the
    /// text of the buffer.
    pub(super) fn finish_restore(&mut self, identity: &RecoveryIdentity, cx: &mut RecoveryCx<'_>) {
        self.settle(identity, Ok(RecoveryOutcome::Restored), cx);
        self.end_round(identity.buffer, false);
    }

    /// Publishes the refusal of a restore that the coordinator could not
    /// complete after the file work of its decision.
    pub(super) fn refuse_restore(
        &mut self,
        identity: &RecoveryIdentity,
        refused: RecoveryRefused,
        cx: &mut RecoveryCx<'_>,
    ) {
        self.settle(identity, Err(refused), cx);
        self.end_round(identity.buffer, false);
    }

    /// Continues or ends the round of questions after a discard.
    pub(super) fn end_round(&mut self, buffer: BufferId, discarded: bool) {
        if let Some(listing) = self.candidates.get_mut(&buffer)
            && let Ask::Discarding { total } = listing.ask
        {
            listing.ask = if discarded {
                Ask::Due { total }
            } else {
                Ask::Done
            };
        }
    }

    /// Tells the user that a decision changed nothing. The log keeps the cause.
    pub(super) fn report_unchanged(
        buffers: &Buffers,
        out: &mut Sinks,
        identity: &RecoveryIdentity,
    ) {
        let name = file_name(buffers, identity);
        out.message(
            format!("cannot change the recovery record of {name}; see :logs"),
            MessageLevel::Warning,
        );
    }

    /// Publishes the outcome of one decision and updates the list.
    pub(super) fn settle(
        &mut self,
        identity: &RecoveryIdentity,
        outcome: Result<RecoveryOutcome, RecoveryRefused>,
        cx: &mut RecoveryCx<'_>,
    ) {
        if matches!(outcome, Err(RecoveryRefused::Failed)) {
            Self::report_unchanged(cx.buffers, cx.out, identity);
        }
        let closed = cx.buffers.get(identity.buffer).is_none();
        let Some(listing) = self.candidates.get_mut(&identity.buffer) else {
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
            self.candidates.remove(&identity.buffer);
        }
        cx.out.reduction.events.commit(
            slot,
            EditorEvent::RecoveryDecided {
                identity: identity.clone(),
                outcome,
            },
        );
    }
}

/// Returns the file name that a message about one record shows.
/// Reports whether a restore of a large record must be refused: its changes
/// need the file that they started from, and the file is gone or its load
/// ended early (D-046).
fn refuses_large(candidate: &Candidate, identity: &RecoveryIdentity, cx: &RecoveryCx<'_>) -> bool {
    candidate.listed.record().is_large()
        && (cx.large.is_read_only(identity.buffer)
            || cx
                .buffers
                .get(identity.buffer)
                .is_none_or(|file| *file.recovery_baseline() == RecoveryBaseline::Missing))
}

fn file_name(buffers: &Buffers, identity: &RecoveryIdentity) -> String {
    match buffers.get(identity.buffer) {
        Some(file) => file.name().to_owned(),
        // The buffer closed while the decision ran.
        None => identity.path.as_path().display().to_string(),
    }
}
