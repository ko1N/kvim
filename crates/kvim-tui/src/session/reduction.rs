//! The reduction of one input: the redraw and the refusal that an entry point
//! returns, and the events that a host reads.
//!
//! Each entry point begins one input, runs it, and finishes it as one
//! `Reduction`. A write and a released slot leave as events. See
//! `docs/embedding.md`.

use std::mem;
use std::time::Duration;

use kvim_path::FileLocation;

use super::Session;
use super::held_input::HeldInput;
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::embed::{
    EditorEvent, EditorInstanceId, EditorOutbox, EventReservation, InputRequest, PublishedEvent,
    Reduction, ReductionOutcome, Refusal,
};

/// The state that one input reduction reads and writes.
pub(super) struct ReductionState {
    /// The bounded facts that the host still has to read.
    pub(super) events: EditorOutbox,
    /// What the running input reduction reports to the host.
    ///
    /// A focus boundary, a close request, and a refusal leave the editor with
    /// the answer of the input that produced them, so none of them needs a
    /// queue slot. See `docs/embedding.md`.
    pub(super) outcome: ReductionOutcome,
    /// The outbox slot that the running save owns.
    ///
    /// The editor runs one file operation at a time, so one slot covers every
    /// save. The reservation exists before the write starts, so a completed
    /// write always owns the slot of its `FileWritten` fact.
    pub(super) write_slot: Option<EventReservation>,
    /// The outbox slot that the running workspace mutation owns.
    pub(super) mutation_slot: Option<EventReservation>,
}

impl ReductionState {
    /// Creates the state of an editor that has reduced no input.
    pub(super) fn new(instance: EditorInstanceId) -> Self {
        Self {
            events: EditorOutbox::new(instance),
            outcome: ReductionOutcome::Applied,
            write_slot: None,
            mutation_slot: None,
        }
    }
}

impl Session {
    /// Takes the next fact or request that the host must read.
    ///
    /// The mandatory facts of the durable operations leave first, then the
    /// active file, then the coalesced redraw request. See `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorEvent, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let reduction = session.apply_command(Command::SplitAdaptive, None, None, Duration::ZERO);
    /// assert_eq!(reduction.instance, session.instance());
    ///
    /// let published = session.take_event().expect("the split needs one frame");
    /// assert_eq!(published.instance, session.instance());
    /// assert_eq!(published.event, EditorEvent::RedrawRequested);
    /// ```
    #[must_use]
    pub fn take_event(&mut self) -> Option<PublishedEvent> {
        self.publish_pending_recovery_events();
        let event = self.reduction.events.take();
        self.publish_pending_recovery_events();
        event
    }

    /// Starts one input reduction.
    pub(super) fn begin_input(&mut self, now: Duration) {
        self.advance_clock(now);
        self.reduction.outcome = ReductionOutcome::Applied;
    }

    /// Settles the editor and reports what the input produced.
    pub(super) fn finish_input(&mut self, redraw: Redraw, now: Duration) -> Reduction {
        let settled = self.settle(now).or(redraw);
        self.note_redraw(settled);
        self.finish_reduction()
    }

    /// Reports what the input produced.
    pub(super) fn finish_reduction(&mut self) -> Reduction {
        Reduction {
            instance: self.instance,
            outcome: mem::replace(&mut self.reduction.outcome, ReductionOutcome::Applied),
        }
    }

    /// Holds one host input and answers that it applies.
    pub(super) fn hold_reduction(&mut self, input: HeldInput) -> Reduction {
        let _ = self.hold_input(input);
        self.finish_reduction()
    }

    /// Latches the redraw request of one transition.
    pub(super) fn note_redraw(&mut self, redraw: Redraw) {
        if redraw == Redraw::Needed {
            self.reduction.events.request_redraw();
        }
    }

    /// Refuses one durable change and reports the reason.
    ///
    /// The refusal reaches the host through the reduction and the message
    /// line, so no durable change ever fails without a report. See
    /// `docs/embedding.md`.
    pub(super) fn refuse(&mut self, refusal: Refusal) -> Redraw {
        self.reduction.outcome = ReductionOutcome::Refused(refusal);
        self.set_message(refusal.note(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Records the one request that this input hands to the host.
    pub(super) fn note_request(&mut self, request: InputRequest) {
        self.reduction.outcome = ReductionOutcome::Request(request);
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
    pub(super) fn release_slot(&mut self, slot: Option<EventReservation>) {
        if let Some(slot) = slot {
            self.reduction.events.release(slot);
        }
    }
}
