//! The sinks of the session: the message line, the log, the outcome and outbox
//! of the running reduction, and the clock that the event loop reported last.
//!
//! A unit receives `&mut Sinks` and reports through it, so a report needs no
//! reference to the whole [`Session`](super::Session). See `docs/embedding.md`.

use std::mem;
use std::time::Duration;

use kvim_editor::CommandOutcome;
use kvim_path::FileLocation;

use super::messages::{Message, MessageLevel, Messages};
use super::reduction::ReductionState;
use super::types::Redraw;
use crate::embed::{
    EditorEvent, EditorInstanceId, EventReservation, InputRequest, ReductionOutcome, Refusal,
};
use crate::log::LogSource;

/// The message of an action that reached text that is not resident.
pub(crate) const NOT_RESIDENT_NOTE: &str = "the text is not loaded yet; nothing changed";

/// What every unit of the session writes its reports to.
pub(super) struct Sinks {
    /// The message line, the log, the which-key rows, and the notifications.
    pub(super) messages: Messages,
    /// The outbox, the outcome, and the slots of the running reduction.
    pub(super) reduction: ReductionState,
    /// The elapsed time that the event loop reported last.
    ///
    /// The session reads no clock. The loop passes the elapsed time into every
    /// entry point, and a report that carries no time of its own, such as a
    /// message, uses this value. See `docs/responsiveness.md`.
    pub(super) clock: Duration,
}

impl Sinks {
    /// Creates the sinks of an editor that reported nothing.
    pub(super) fn new(instance: EditorInstanceId, embedded_which_key: bool) -> Self {
        Self {
            messages: Messages::new(embedded_which_key),
            reduction: ReductionState::new(instance),
            clock: Duration::ZERO,
        }
    }

    /// Starts one input reduction at the given time.
    pub(super) fn begin(&mut self, now: Duration) {
        self.clock = self.clock.max(now);
        self.reduction.outcome = ReductionOutcome::Applied;
    }

    /// Takes the outcome of the running reduction and resets it.
    pub(super) fn take_outcome(&mut self) -> ReductionOutcome {
        mem::replace(&mut self.reduction.outcome, ReductionOutcome::Applied)
    }

    /// Replaces the message line.
    pub(super) fn message(&mut self, text: impl Into<String>, level: MessageLevel) {
        // The message line and the statusline own every editor report. The
        // notification overlay carries language server progress alone, so an
        // ordinary report never reaches a second surface. See
        // `docs/language-services.md`.
        let message = Message::new(text, level);
        // Every message reaches the message line through this one call, so the
        // log holds every message, including one that another message replaces.
        // See `docs/windows.md`.
        self.messages
            .log
            .record(self.clock, LogSource::MessageLine, level, message.text());
        self.messages.message = Some(message);
    }

    /// Sets the report of a finished save.
    pub(super) fn save_report(&mut self, text: impl Into<String>, level: MessageLevel) {
        self.message(text, level);
        if let Some(message) = &mut self.messages.message {
            message.save_report = true;
        }
    }

    /// Empties the message line and reports whether it held a message.
    pub(super) fn clear_message(&mut self) -> Redraw {
        if self.messages.message.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Records the outcome of one background job in the editor log.
    ///
    /// The job reached no message line, so the log is the one place that holds
    /// the outcome. The entry names the job first and the outcome second, and
    /// it stays one line. See `docs/responsiveness.md`.
    pub(super) fn job(&mut self, job: &str, level: MessageLevel, outcome: &str) {
        self.messages.log.record(
            self.clock,
            LogSource::BackgroundJob,
            level,
            &format!("{job} {outcome}"),
        );
    }

    /// Reports one command outcome on the message line.
    pub(super) fn report(&mut self, outcome: CommandOutcome) -> Redraw {
        match outcome {
            CommandOutcome::RegisterEmpty => {
                self.message("the register is empty", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::HistoryExhausted => {
                self.message("no further change", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::SearchMissed => {
                self.message("no match", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::Rejected => {
                self.message(
                    "the command would add more text than one change holds; nothing changed",
                    MessageLevel::Error,
                );
                Redraw::Needed
            }
            CommandOutcome::RegisterRejected => {
                self.message(
                    "the register would pass its size limit; nothing changed",
                    MessageLevel::Error,
                );
                Redraw::Needed
            }
            CommandOutcome::Changed | CommandOutcome::Applied => Redraw::Needed,
            // An aborted operator and an unhandled command leave the visible
            // state as it was.
            CommandOutcome::OperatorAborted | CommandOutcome::Unhandled => Redraw::Skipped,
        }
    }

    /// Reports an action that reached text that is not resident.
    ///
    /// A command of the editing state never comes here, because it runs again
    /// on a worker. An action of the view that reads beside it ends with this
    /// report and changes nothing. See `docs/large-files.md`.
    pub(super) fn not_resident(&mut self) -> Redraw {
        self.message(NOT_RESIDENT_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Refuses one durable change and reports the reason.
    ///
    /// The refusal reaches the host through the reduction and the message
    /// line, so no durable change ever fails without a report. See
    /// `docs/embedding.md`.
    pub(super) fn refuse(&mut self, refusal: Refusal) -> Redraw {
        self.reduction.outcome = ReductionOutcome::Refused(refusal);
        self.message(refusal.note(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Records the one request that this input hands to the host.
    pub(super) fn request(&mut self, request: InputRequest) {
        self.reduction.outcome = ReductionOutcome::Request(request);
    }

    /// Latches the redraw request of one transition.
    pub(super) fn redraw(&mut self, redraw: Redraw) {
        if redraw == Redraw::Needed {
            self.reduction.events.request_redraw();
        }
    }

    /// Publishes the mandatory fact of one completed write.
    pub(super) fn publish_write(&mut self, slot: Option<EventReservation>, path: FileLocation) {
        match slot {
            Some(slot) => self
                .reduction
                .events
                .commit(slot, EditorEvent::FileWritten { path }),
            None => debug_assert!(
                false,
                "every save reserves its slot before the write starts"
            ),
        }
    }

    /// Publishes the mandatory reconciliation request of one uncertain save.
    pub(super) fn publish_save_reconciliation(
        &mut self,
        slot: Option<EventReservation>,
        path: FileLocation,
    ) {
        match slot {
            Some(slot) => self
                .reduction
                .events
                .commit(slot, EditorEvent::SaveReconciliationRequired { path }),
            None => debug_assert!(
                false,
                "every save reserves its slot before the write starts"
            ),
        }
    }

    /// Returns the slot of one operation that produced no durable change.
    pub(super) fn release(&mut self, slot: Option<EventReservation>) {
        if let Some(slot) = slot {
            self.reduction.events.release(slot);
        }
    }
}

#[cfg(test)]
#[path = "out_tests.rs"]
mod tests;
