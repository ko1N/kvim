//! The one file operation that runs, as one state.
//!
//! The editor runs one file operation at a time. The request that waits for the
//! worker, the operation that input waits for, and the outbox slot of a write
//! used to be three separate fields whose legal combinations lived in
//! assertions. One enum names each legal combination, so an illegal one cannot
//! exist. See `docs/files.md`.

use kvim_workspace::FileRequest;
use std::mem;

use super::PendingFile;
use crate::embed::EventReservation;

/// The state of the one running file operation.
///
/// The enum stands for the legal combinations only: a request that waits in
/// the outbox always has its operation, and a slot always belongs to one
/// operation that has not settled yet.
#[derive(Debug, Default)]
#[expect(
    clippy::large_enum_variant,
    reason = "the session holds one activity that changes state in place, so the size gap costs no copy"
)]
pub(in crate::session) enum FileActivity {
    /// No file operation runs.
    #[default]
    Idle,
    /// The operation waits for the event loop to take its request.
    Queued {
        request: FileRequest,
        pending: PendingFile,
        /// The outbox slot that a write reserved before it started.
        slot: Option<EventReservation>,
    },
    /// The worker runs the operation, or the session itself runs a tree change.
    Running {
        pending: PendingFile,
        slot: Option<EventReservation>,
    },
    /// The operation ended and its slot has not left yet.
    Settled { slot: EventReservation },
}

impl FileActivity {
    /// Reports whether one operation runs or waits for the event loop.
    pub(in crate::session) fn is_busy(&self) -> bool {
        matches!(self, Self::Queued { .. } | Self::Running { .. })
    }

    /// Reports whether a request waits for the event loop.
    pub(in crate::session) fn is_queued(&self) -> bool {
        matches!(self, Self::Queued { .. })
    }

    /// Returns the operation that input waits for.
    pub(in crate::session) fn pending(&self) -> Option<&PendingFile> {
        match self {
            Self::Queued { pending, .. } | Self::Running { pending, .. } => Some(pending),
            Self::Idle | Self::Settled { .. } => None,
        }
    }

    /// Returns the operation that input waits for, for an update in place.
    pub(in crate::session) fn pending_mut(&mut self) -> Option<&mut PendingFile> {
        match self {
            Self::Queued { pending, .. } | Self::Running { pending, .. } => Some(pending),
            Self::Idle | Self::Settled { .. } => None,
        }
    }

    /// Queues one request and its operation.
    pub(in crate::session) fn queue(&mut self, request: FileRequest, pending: PendingFile) {
        debug_assert!(
            !self.is_busy(),
            "the editor runs one file operation at a time"
        );
        debug_assert!(
            !matches!(self, Self::Settled { .. }),
            "a write settles its slot before the next operation starts"
        );
        *self = Self::Queued {
            request,
            pending,
            slot: None,
        };
    }

    /// Starts one operation that the session runs itself and that has no
    /// request.
    pub(in crate::session) fn begin(&mut self, pending: PendingFile) {
        debug_assert!(
            !self.is_busy(),
            "the editor runs one file operation at a time"
        );
        *self = Self::Running {
            pending,
            slot: None,
        };
    }

    /// Takes the request that the event loop submits. The operation runs from
    /// then on.
    pub(in crate::session) fn take_request(&mut self) -> Option<FileRequest> {
        match mem::take(self) {
            Self::Queued {
                request,
                pending,
                slot,
            } => {
                *self = Self::Running { pending, slot };
                Some(request)
            }
            other => {
                *self = other;
                None
            }
        }
    }

    /// Holds the slot that the running write owns.
    pub(in crate::session) fn hold_slot(&mut self, held: EventReservation) {
        match self {
            Self::Queued { slot, .. } | Self::Running { slot, .. } => {
                debug_assert!(slot.is_none(), "one write owns one slot");
                *slot = Some(held);
            }
            Self::Idle | Self::Settled { .. } => {
                debug_assert!(false, "a slot belongs to a running operation");
            }
        }
    }

    /// Reports whether a slot is held.
    pub(in crate::session) fn holds_slot(&self) -> bool {
        match self {
            Self::Queued { slot, .. } | Self::Running { slot, .. } => slot.is_some(),
            Self::Settled { .. } => true,
            Self::Idle => false,
        }
    }

    /// Takes the operation. A slot that it holds stays until `take_slot`.
    pub(in crate::session) fn take_pending(&mut self) -> Option<PendingFile> {
        match mem::take(self) {
            Self::Queued { pending, slot, .. } | Self::Running { pending, slot } => {
                if let Some(slot) = slot {
                    *self = Self::Settled { slot };
                }
                Some(pending)
            }
            other => {
                *self = other;
                None
            }
        }
    }

    /// Takes the slot of the write. The operation, if it still exists, stays.
    pub(in crate::session) fn take_slot(&mut self) -> Option<EventReservation> {
        match mem::take(self) {
            Self::Settled { slot } => Some(slot),
            Self::Queued {
                request,
                pending,
                slot,
            } => {
                *self = Self::Queued {
                    request,
                    pending,
                    slot: None,
                };
                slot
            }
            Self::Running { pending, slot } => {
                *self = Self::Running {
                    pending,
                    slot: None,
                };
                slot
            }
            Self::Idle => None,
        }
    }

    /// Ends the operation and drops its request. The slot, if any, stays for
    /// `take_slot`.
    pub(in crate::session) fn end(&mut self) {
        let _ = self.take_pending();
    }
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;
