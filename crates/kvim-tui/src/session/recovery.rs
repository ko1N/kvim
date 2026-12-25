//! The crash-recovery state of one session: its records, its pending decisions,
//! and the ordered file work of both.
//!
//! Each file-backed buffer has one lane. A lane runs at most one job at a time
//! and keeps one waiting [`Step`], so later requests merge into it instead of
//! queueing. Every file operation, also taking and releasing a lock, runs in a
//! job on the recovery worker lane. See `docs/files.md`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_path::WorktreeRelativePath;
use kvim_workspace::{
    BufferId, DurableOutcome, FileBuffer, OpenedRecovery, Protection, RECOVERY_NAMES_MAX,
    RecoveryBaseline, RecoveryError, RecoveryHandle, RecoveryRecord, RecoveryRefusal,
    UndecidedRecord, render_content,
};

use super::{BufferAnalysis, MessageLevel, Redraw, Session};
use crate::embed::{EditorEvent, EditorInstanceId, EventReservation};

/// The name of one failed crash-recovery checkpoint.
pub(crate) const JOB_RECOVERY: &str = "recovery checkpoint";

/// What one step does to the record of the session.
#[derive(Clone, Debug)]
pub(super) enum Change {
    Keep,
    Write(RecoveryRecord),
    Delete,
}

/// A restore or a discard that waits for its file work.
#[derive(Clone, Debug)]
pub(super) struct Deciding {
    identity: RecoveryIdentity,
    kind: RecoveryDecision,
    listed: UndecidedRecord,
}

/// The owner of one lane of recovery jobs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RecoveryLane {
    /// The lane of one loaded buffer.
    Buffer(BufferId),
    /// One job for a file that no buffer holds, with its number.
    Detached(u32),
}

impl RecoveryLane {
    /// Returns the runtime slot of this lane. The lowest bit separates the two
    /// kinds, so no detached job supersedes the job of a buffer.
    pub(crate) fn slot(self) -> u32 {
        match self {
            Self::Buffer(buffer) => {
                debug_assert!(
                    buffer.get() <= u32::MAX >> 1,
                    "a session numbers its buffers from one upwards"
                );
                buffer.get() << 1
            }
            Self::Detached(number) => number << 1 | 1,
        }
    }

    /// Returns the lane of one runtime slot that [`Self::slot`] produced.
    pub(crate) fn from_slot(slot: u32) -> Self {
        if slot & 1 == 0 {
            Self::Buffer(BufferId::new(slot >> 1))
        } else {
            Self::Detached(slot >> 1)
        }
    }

    /// Returns the buffer of this lane.
    const fn buffer(self) -> Option<BufferId> {
        match self {
            Self::Buffer(buffer) => Some(buffer),
            Self::Detached(_) => None,
        }
    }
}

/// The file work that one lane owes.
///
/// A job applies the parts in the order of the fields.
#[derive(Clone, Debug)]
pub(super) struct Step {
    /// The path of the buffer. A different path moves the record first.
    pub(super) target: PathBuf,
    /// The previous path of a renamed file, whose undecided records move too.
    moved_from: Option<PathBuf>,
    decision: Option<Deciding>,
    pub(super) change: Change,
    /// The buffer is gone, so the job releases the name.
    close: bool,
}

impl Step {
    fn keep(target: PathBuf) -> Self {
        Self {
            target,
            moved_from: None,
            decision: None,
            change: Change::Keep,
            close: false,
        }
    }

    /// Merges a newer request into this one.
    fn absorb(mut self, newer: Self) -> Self {
        self.target = newer.target;
        self.moved_from = self.moved_from.or(newer.moved_from);
        self.decision = self.decision.or(newer.decision);
        if !matches!(newer.change, Change::Keep) {
            self.change = newer.change;
        }
        self.close |= newer.close;
        self
    }
}

#[derive(Debug, Default)]
enum Activity {
    #[default]
    Idle,
    /// The job that runs, kept for a retry.
    Running(Step),
    /// A failed step waits until a newer request permits one retry.
    Paused,
}

#[derive(Debug)]
pub(super) struct Lane {
    handle: RecoveryHandle,
    pub(super) pending: Option<Step>,
    activity: Activity,
    saturation_reported: bool,
    /// The message about an unprotected buffer showed once.
    warned: bool,
}

impl Lane {
    fn new(handle: RecoveryHandle) -> Self {
        Self {
            handle,
            pending: None,
            activity: Activity::Idle,
            saturation_reported: false,
            warned: false,
        }
    }

    fn request(&mut self, step: Step) {
        self.pending = Some(match self.pending.take() {
            Some(pending) => pending.absorb(step),
            None => step,
        });
        if matches!(self.activity, Activity::Paused) {
            self.activity = Activity::Idle;
        }
    }
}

#[derive(Debug)]
struct Candidate {
    serial: u64,
    listed: UndecidedRecord,
    event_pending: bool,
    /// The event slot of a decision that waits for its file work.
    deciding: Option<EventReservation>,
}

/// The bounded recovery state of the loaded buffers.
#[derive(Debug, Default)]
pub(super) struct Recovery {
    pub(super) lanes: BTreeMap<RecoveryLane, Lane>,
    candidates: BTreeMap<BufferId, Vec<Candidate>>,
    /// The number of candidates that this session listed.
    listed: u64,
    /// The number of the next detached lane.
    detached: u32,
}

/// One recovery job that the committing worker must run.
#[derive(Clone, Debug)]
pub struct RecoveryCheckpoint {
    instance: EditorInstanceId,
    lane: RecoveryLane,
    handle: RecoveryHandle,
    pub(super) step: Step,
}

impl RecoveryCheckpoint {
    /// Returns the lane that owns this job.
    #[must_use]
    pub(crate) const fn lane(&self) -> RecoveryLane {
        self.lane
    }

    /// Runs the durable recovery work off the event loop.
    #[must_use]
    pub fn run(self) -> RecoveryCheckpointResult {
        let Self {
            instance,
            lane,
            handle,
            step,
        } = self;
        let mut result = RecoveryCheckpointResult {
            instance,
            lane,
            protection: Protection::Protected,
            moved: Vec::new(),
            decision: None,
            failures: Vec::new(),
            change_failed: false,
        };
        if let Some(from) = &step.moved_from {
            let (moved, failures) = handle.move_undecided(from, &step.target);
            result.moved = moved;
            result.failures = failures;
        }
        let retargeted = result.settle(handle.retarget(&step.target));
        if let Some(deciding) = step.decision.as_ref().filter(|_| retargeted) {
            // A rename in this job gave the listed record another name.
            let listed = result
                .moved
                .iter()
                .find(|(old, _)| *old == deciding.listed)
                .map_or(&deciding.listed, |(_, new)| new);
            result.decision = Some(match deciding.kind {
                RecoveryDecision::Restore => handle.adopt(listed),
                RecoveryDecision::Discard => handle.discard(listed),
                RecoveryDecision::Defer => Ok(()),
            });
        }
        if retargeted {
            let changed = match &step.change {
                Change::Keep => true,
                Change::Write(record) => result.settle(handle.write(record)),
                Change::Delete => match handle.delete() {
                    DurableOutcome::Committed(()) => true,
                    DurableOutcome::Unchanged(error) => result.fail(error),
                    DurableOutcome::Indeterminate(report) => result.fail(report.into_primary()),
                },
            };
            result.change_failed = !changed;
        } else {
            result.change_failed = true;
        }
        if step.close {
            handle.release();
        }
        result
    }
}

/// The outcome of one recovery job.
#[derive(Debug)]
pub struct RecoveryCheckpointResult {
    pub(super) instance: EditorInstanceId,
    lane: RecoveryLane,
    protection: Protection,
    moved: Vec<(UndecidedRecord, UndecidedRecord)>,
    decision: Option<Result<(), RecoveryRefusal>>,
    failures: Vec<RecoveryError>,
    change_failed: bool,
}

impl RecoveryCheckpointResult {
    fn fail(&mut self, error: RecoveryError) -> bool {
        self.failures.push(error);
        false
    }

    fn settle(&mut self, outcome: DurableOutcome<Protection, RecoveryError>) -> bool {
        match outcome {
            DurableOutcome::Committed(protection) => {
                if protection == Protection::Unprotected {
                    self.protection = protection;
                }
                true
            }
            DurableOutcome::Unchanged(error) => self.fail(error),
            DurableOutcome::Indeterminate(report) => self.fail(report.into_primary()),
        }
    }
}

/// Why the runtime refused one recovery submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecoverySubmissionFailure {
    /// The dedicated bounded lane currently has no capacity.
    Saturated,
    /// The runtime cannot accept this job later.
    Cancelled,
}

/// The address of one undecided record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryIdentity {
    pub(super) instance: EditorInstanceId,
    buffer: BufferId,
    pub(super) serial: u64,
    path: WorktreeRelativePath,
}

impl RecoveryIdentity {
    /// Returns the editor that owns the candidate.
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }

    /// Returns the bounded contained target path.
    pub const fn path(&self) -> &WorktreeRelativePath {
        &self.path
    }
}

/// A user's decision for one undecided record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryDecision {
    /// Replace the buffer text with the recovered text.
    Restore,
    /// Keep the buffer text and delete the record.
    Discard,
    /// Keep the buffer text and the record.
    Defer,
}

/// Why one decision was not accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryDecisionError {
    /// The decision belongs to another editor.
    WrongInstance,
    /// The candidate is not listed any more.
    Stale,
    /// Another decision of this buffer waits for its file work.
    Busy,
    /// The event queue has no room for the outcome.
    Saturated,
}

/// What an accepted decision did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryOutcome {
    /// Recovered text replaced the buffer text.
    Restored,
    /// The record is gone.
    Discarded,
    /// The record stays and remains listed.
    Deferred,
}

/// Why the file work of an accepted decision changed nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryRefused {
    /// A living editor holds the record.
    Held,
    /// The record no longer exists.
    Gone,
    /// The buffer closed before the record could be restored.
    BufferClosed,
    /// A file operation failed.
    Failed,
}

/// How the recovery baseline relates to the file of the buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryStatus {
    /// The file holds the text that the recovered changes started from.
    Current,
    /// The file changed after these changes were made.
    FileChanged,
    /// The file no longer exists.
    FileGone,
}

fn status_of(file: &FileBuffer, listed: &UndecidedRecord) -> RecoveryStatus {
    let baseline = file.recovery_baseline();
    if baseline == listed.record().baseline() {
        RecoveryStatus::Current
    } else if *baseline == RecoveryBaseline::Missing {
        RecoveryStatus::FileGone
    } else {
        RecoveryStatus::FileChanged
    }
}

impl Session {
    /// Installs the lane and the candidates of one opened buffer.
    ///
    /// Returns whether a recovery message replaces the open report.
    pub(super) fn publish_recovery(
        &mut self,
        buffer: BufferId,
        opened: Option<Box<OpenedRecovery>>,
    ) -> bool {
        let Some(opened) = opened else {
            return false;
        };
        let OpenedRecovery { handle, scan } = *opened;
        let mut lane = Lane::new(handle);
        let scan = match scan {
            Ok(scan) => scan,
            Err(error) => {
                // A later write claims again and reports its own failure.
                self.record_recovery_error(&error);
                self.recovery
                    .lanes
                    .insert(RecoveryLane::Buffer(buffer), lane);
                return false;
            }
        };
        lane.warned = scan.protection == Protection::Unprotected;
        self.recovery
            .lanes
            .insert(RecoveryLane::Buffer(buffer), lane);
        let file = self
            .buffers
            .get(buffer)
            .expect("the recovery state belongs to the inserted buffer");
        let name = file.name().to_owned();
        let first = scan.undecided.first().map(|listed| status_of(file, listed));
        if !scan.undecided.is_empty() {
            let candidates = scan
                .undecided
                .into_iter()
                .map(|listed| {
                    self.recovery.listed += 1;
                    Candidate {
                        serial: self.recovery.listed,
                        listed,
                        event_pending: true,
                        deciding: None,
                    }
                })
                .collect();
            self.recovery.candidates.insert(buffer, candidates);
            self.publish_pending_recovery_events();
        }
        match first {
            Some(RecoveryStatus::Current) => self.set_message(
                "unsaved edits were found; restore, discard, or defer them",
                MessageLevel::Warning,
            ),
            Some(RecoveryStatus::FileChanged | RecoveryStatus::FileGone) => self.set_message(
                "unsaved edits were retained because the file changed or is missing",
                MessageLevel::Warning,
            ),
            None => {}
        }
        if scan.open_elsewhere {
            self.set_message(
                format!("{name} is open in another kvim process"),
                MessageLevel::Warning,
            );
        }
        if scan.protection == Protection::Unprotected {
            self.warn_unprotected(&name);
        }
        first.is_some() || scan.open_elsewhere || scan.protection == Protection::Unprotected
    }

    fn warn_unprotected(&mut self, name: &str) {
        self.set_message(
            format!(
                "{name} holds {RECOVERY_NAMES_MAX} recovery records; new edits have no crash \
                 protection until you restore or discard one with :recover"
            ),
            MessageLevel::Warning,
        );
    }

    /// Queues the record change that the current buffer text needs: its
    /// checkpoint while it is modified, and the deletion once it is clean.
    pub(super) fn queue_recovery_checkpoint(&mut self, buffer: BufferId) {
        if !self.settings.files.recovery_enabled {
            return;
        }
        let Some(file) = self.buffers.get(buffer) else {
            return;
        };
        let (Some(state_directory), Some(target)) = (self.state_directory.as_ref(), file.target())
        else {
            return;
        };
        let change = if file.is_modified() {
            match RecoveryRecord::new(
                target,
                file.recovery_baseline().clone(),
                file.text().revision(),
                render_content(file.text()),
                self.settings.files.recovery_max_bytes,
                self.settings.files.max_file_bytes,
            ) {
                Ok(record) => Change::Write(record),
                Err(error) => {
                    self.record_recovery_error(&error);
                    return;
                }
            }
        } else {
            Change::Delete
        };
        let target = target.as_path().to_path_buf();
        let lane = self
            .recovery
            .lanes
            .entry(RecoveryLane::Buffer(buffer))
            .or_insert_with(|| {
                Lane::new(RecoveryHandle::new(state_directory.clone(), target.clone()))
            });
        lane.request(Step {
            change,
            ..Step::keep(target)
        });
    }

    /// Moves the records of one buffer after a rename gave it a new path.
    pub(super) fn queue_recovery_rename(&mut self, buffer: BufferId, from: PathBuf) {
        self.queue_recovery_checkpoint(buffer);
        let (Some(lane), Some(target)) = (
            self.recovery.lanes.get_mut(&RecoveryLane::Buffer(buffer)),
            self.buffers.get(buffer).and_then(FileBuffer::target),
        ) else {
            return;
        };
        lane.request(Step {
            moved_from: Some(from),
            ..Step::keep(target.as_path().to_path_buf())
        });
    }

    /// Moves the undecided records of a renamed file that no buffer holds.
    pub(super) fn queue_recovery_move(&mut self, from: PathBuf, to: PathBuf) {
        if !self.settings.files.recovery_enabled {
            return;
        }
        let Some(state_directory) = self.state_directory.as_ref() else {
            return;
        };
        let handle = RecoveryHandle::new(state_directory.clone(), to.clone());
        self.queue_detached(
            handle,
            Step {
                moved_from: Some(from),
                close: true,
                ..Step::keep(to)
            },
        );
    }

    /// Releases the name of an open whose buffer the session does not keep.
    pub(super) fn discard_open_recovery(
        &mut self,
        opened: Option<Box<OpenedRecovery>>,
        target: PathBuf,
    ) {
        if let Some(opened) = opened {
            opened.handle.close_soon();
            self.queue_detached(
                opened.handle,
                Step {
                    close: true,
                    ..Step::keep(target)
                },
            );
        }
    }

    fn queue_detached(&mut self, handle: RecoveryHandle, step: Step) {
        let key = RecoveryLane::Detached(self.recovery.detached);
        // The number stays inside the bits that the runtime slot keeps.
        self.recovery.detached = (self.recovery.detached + 1) & (u32::MAX >> 1);
        let mut lane = Lane::new(handle);
        lane.request(step);
        self.recovery.lanes.insert(key, lane);
    }

    /// Deletes the record of one buffer and releases its name, for a buffer
    /// that closes or whose changes the user discards with the editor.
    ///
    /// The undecided records stay.
    pub(super) fn close_recovery(&mut self, buffer: BufferId) {
        if let Some(candidates) = self.recovery.candidates.get_mut(&buffer) {
            candidates.retain(|candidate| candidate.deciding.is_some());
        }
        let Some(target) = self
            .buffers
            .get(buffer)
            .and_then(FileBuffer::target)
            .map(|target| target.as_path().to_path_buf())
        else {
            return;
        };
        if let Some(lane) = self.recovery.lanes.get_mut(&RecoveryLane::Buffer(buffer)) {
            lane.handle.close_soon();
            lane.request(Step {
                change: Change::Delete,
                close: true,
                ..Step::keep(target)
            });
        }
    }

    pub(crate) fn has_queued_recovery_work(&self) -> bool {
        self.recovery
            .lanes
            .values()
            .any(|lane| matches!(lane.activity, Activity::Idle) && lane.pending.is_some())
    }

    pub(crate) fn has_submitted_recovery_work(&self) -> bool {
        self.recovery
            .lanes
            .values()
            .any(|lane| matches!(lane.activity, Activity::Running(_)))
    }

    /// Takes one queued recovery job exactly once.
    pub fn take_recovery_checkpoint(&mut self) -> Option<RecoveryCheckpoint> {
        let (&key, lane) =
            self.recovery.lanes.iter_mut().find(|(_, lane)| {
                matches!(lane.activity, Activity::Idle) && lane.pending.is_some()
            })?;
        let mut step = lane
            .pending
            .take()
            .expect("the search found a waiting step");
        // A decision runs alone. A restore replaces the text, so the change
        // that waits behind it must see that text first.
        if step.decision.is_some() && (step.close || !matches!(step.change, Change::Keep)) {
            lane.pending = Some(Step {
                change: std::mem::replace(&mut step.change, Change::Keep),
                close: std::mem::take(&mut step.close),
                ..Step::keep(step.target.clone())
            });
        }
        lane.activity = Activity::Running(step.clone());
        Some(RecoveryCheckpoint {
            instance: self.instance,
            lane: key,
            handle: lane.handle.clone(),
            step,
        })
    }

    /// Applies one completed recovery job.
    #[must_use]
    pub fn apply_recovery_checkpoint(&mut self, result: RecoveryCheckpointResult) -> Redraw {
        if result.instance != self.instance {
            return Redraw::Skipped;
        }
        let key = result.lane;
        let Some(lane) = self.recovery.lanes.get_mut(&key) else {
            return Redraw::Skipped;
        };
        let Activity::Running(step) = std::mem::take(&mut lane.activity) else {
            return Redraw::Skipped;
        };
        lane.saturation_reported = false;
        let warn = result.protection == Protection::Unprotected && !lane.warned;
        lane.warned |= warn;
        if step.close {
            self.recovery.lanes.remove(&key);
        } else if result.change_failed {
            Self::retain_failed(lane, step.clone());
        }
        for failure in &result.failures {
            self.record_recovery_error(failure);
        }
        for (old, new) in result.moved {
            if let Some(candidate) = key
                .buffer()
                .and_then(|buffer| self.recovery.candidates.get_mut(&buffer))
                .and_then(|list| list.iter_mut().find(|candidate| candidate.listed == old))
            {
                candidate.listed = new;
            }
        }
        let mut redraw = Redraw::Skipped;
        let name = key
            .buffer()
            .and_then(|buffer| self.buffers.get(buffer))
            .map(|file| file.name().to_owned());
        if warn && let Some(name) = name {
            self.warn_unprotected(&name);
            redraw = Redraw::Needed;
        }
        if let Some(deciding) = step.decision {
            redraw = redraw.or(match result.decision {
                Some(outcome) => self.finish_decision(deciding, outcome),
                // The record did not move to the path of the buffer.
                None => {
                    self.settle_decision(&deciding.identity, Err(RecoveryRefused::Failed));
                    Redraw::Needed
                }
            });
        }
        if redraw == Redraw::Needed {
            self.events.request_redraw();
        }
        redraw
    }

    /// Keeps one failed step until a newer request permits one retry. A newer
    /// deletion or close runs at once.
    fn retain_failed(lane: &mut Lane, failed: Step) {
        let failed = Step {
            moved_from: None,
            decision: None,
            ..failed
        };
        let runs = lane
            .pending
            .as_ref()
            .is_some_and(|newer| newer.close || matches!(newer.change, Change::Delete));
        lane.pending = Some(match lane.pending.take() {
            Some(newer) => failed.absorb(newer),
            None => failed,
        });
        if !runs {
            lane.activity = Activity::Paused;
        }
    }

    /// Retains the job after a refused submission.
    #[must_use]
    pub(crate) fn refuse_recovery_checkpoint(
        &mut self,
        checkpoint: RecoveryCheckpoint,
        failure: RecoverySubmissionFailure,
    ) -> Redraw {
        let Some(lane) = self.recovery.lanes.get_mut(&checkpoint.lane) else {
            return Redraw::Skipped;
        };
        match failure {
            RecoverySubmissionFailure::Saturated => {
                lane.activity = Activity::Idle;
                lane.pending = Some(match lane.pending.take() {
                    Some(newer) => checkpoint.step.absorb(newer),
                    None => checkpoint.step,
                });
                if !std::mem::replace(&mut lane.saturation_reported, true) {
                    self.record_job(
                        JOB_RECOVERY,
                        MessageLevel::Warning,
                        "the worker service accepted no job",
                    );
                }
                Redraw::Skipped
            }
            RecoverySubmissionFailure::Cancelled => self
                .fail_recovery_checkpoint(checkpoint.lane, "the recovery checkpoint was cancelled"),
        }
    }

    /// Retains the newest step after an accepted runtime job fails.
    #[must_use]
    pub(crate) fn fail_recovery_checkpoint(
        &mut self,
        key: RecoveryLane,
        reason: &'static str,
    ) -> Redraw {
        let Some(lane) = self.recovery.lanes.get_mut(&key) else {
            return Redraw::Skipped;
        };
        let Activity::Running(step) = std::mem::take(&mut lane.activity) else {
            return Redraw::Skipped;
        };
        let decision = step.decision.clone();
        Self::retain_failed(lane, step);
        self.record_job(JOB_RECOVERY, MessageLevel::Warning, reason);
        if let Some(deciding) = decision {
            self.settle_decision(&deciding.identity, Err(RecoveryRefused::Failed));
        }
        Redraw::Skipped
    }

    pub(super) fn record_recovery_error(&mut self, error: &dyn std::error::Error) {
        let mut report = format!("failed: {error}");
        let mut source = error.source();
        while let Some(error) = source {
            report.push_str(": ");
            report.push_str(&error.to_string());
            source = error.source();
        }
        self.record_job(JOB_RECOVERY, MessageLevel::Warning, &report);
    }

    /// Lists every undecided record, newest first for each file.
    pub(crate) fn recovery_candidates(&self) -> Vec<(RecoveryIdentity, RecoveryStatus)> {
        self.recovery
            .candidates
            .iter()
            .filter_map(|(&buffer, list)| Some((buffer, self.buffers.get(buffer)?, list)))
            .flat_map(|(buffer, file, list)| {
                list.iter().filter_map(move |candidate| {
                    Some((
                        RecoveryIdentity {
                            instance: self.instance,
                            buffer,
                            serial: candidate.serial,
                            path: file.target()?.relative_path().clone(),
                        },
                        status_of(file, &candidate.listed),
                    ))
                })
            })
            .collect()
    }

    pub(super) fn publish_pending_recovery_events(&mut self) {
        let mut candidates = self.recovery.candidates.values().flatten();
        if !candidates.any(|candidate| candidate.event_pending) {
            return;
        }
        let listed = self.recovery_candidates();
        for (identity, status) in listed {
            let Some(candidate) = self
                .recovery
                .candidates
                .get_mut(&identity.buffer)
                .and_then(|list| {
                    list.iter_mut()
                        .find(|candidate| candidate.serial == identity.serial)
                })
                .filter(|candidate| candidate.event_pending)
            else {
                continue;
            };
            if self.events.note_recovery(identity, status).is_err() {
                return;
            }
            candidate.event_pending = false;
        }
    }

    /// Accepts one decision. Its outcome arrives as one
    /// [`EditorEvent::RecoveryDecided`].
    pub(crate) fn decide_recovery(
        &mut self,
        identity: &RecoveryIdentity,
        decision: RecoveryDecision,
    ) -> Result<(), RecoveryDecisionError> {
        if identity.instance != self.instance {
            return Err(RecoveryDecisionError::WrongInstance);
        }
        let list = self
            .recovery
            .candidates
            .get_mut(&identity.buffer)
            .ok_or(RecoveryDecisionError::Stale)?;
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
        let slot = self
            .events
            .reserve()
            .map_err(|_| RecoveryDecisionError::Saturated)?;
        if decision == RecoveryDecision::Defer {
            self.events.commit(
                slot,
                EditorEvent::RecoveryDecided {
                    identity: identity.clone(),
                    outcome: Ok(RecoveryOutcome::Deferred),
                },
            );
            self.set_message("recovered edits were deferred", MessageLevel::Info);
            self.events.request_redraw();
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
        let outcome = match outcome {
            Ok(()) if deciding.kind == RecoveryDecision::Discard => {
                self.set_message("recovered edits were discarded", MessageLevel::Info);
                // A name is free now, so unsaved text can have a record again.
                self.queue_recovery_checkpoint(buffer);
                Ok(RecoveryOutcome::Discarded)
            }
            Ok(()) if self.buffers.get(buffer).is_none() => Err(RecoveryRefused::BufferClosed),
            Ok(()) => {
                self.restore_recovery(buffer, deciding.listed.record());
                Ok(RecoveryOutcome::Restored)
            }
            Err(RecoveryRefusal::Held) => Err(RecoveryRefused::Held),
            Err(RecoveryRefusal::Gone) => Err(RecoveryRefused::Gone),
            Err(error @ RecoveryRefusal::Failed(_)) => {
                self.record_recovery_error(&error);
                Err(RecoveryRefused::Failed)
            }
        };
        self.settle_decision(&deciding.identity, outcome);
        Redraw::Needed
    }

    /// Publishes the outcome of one decision and updates the list.
    fn settle_decision(
        &mut self,
        identity: &RecoveryIdentity,
        outcome: Result<RecoveryOutcome, RecoveryRefused>,
    ) {
        let closed = self.buffers.get(identity.buffer).is_none();
        let Some(list) = self.recovery.candidates.get_mut(&identity.buffer) else {
            return;
        };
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
        }
        if list.is_empty() {
            self.recovery.candidates.remove(&identity.buffer);
        }
        self.events.commit(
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
            BufferBytesMax::new(self.settings.files.max_file_bytes)
                .expect("settings are realized before recovery"),
        )
        .expect("the worker listed only text inside this buffer's bound");
        let transaction =
            EditTransaction::single(start, TextChange::replace(range, recovered.to_string()));
        file.text_mut()
            .apply(transaction)
            .expect("the worker listed only text inside this buffer's bound");
        self.language.mark_resync(buffer);
        self.language.forget_diagnostics(buffer);
        if let Some(entry) = self.analysis.get_mut(&buffer) {
            *entry = BufferAnalysis::default();
        }
        if self
            .analysis_pending
            .as_ref()
            .is_some_and(|target| target.analyzes(buffer))
        {
            self.analysis_pending = None;
        }
        self.text_changed(buffer, None);
        self.queue_recovery_checkpoint(buffer);
        self.set_message("recovered edits were restored", MessageLevel::Warning);
    }

    #[cfg(test)]
    pub(crate) fn pending_recovery(&self) -> Option<RecoveryIdentity> {
        self.recovery_candidates()
            .into_iter()
            .map(|(identity, _)| identity)
            .find(|identity| identity.buffer == self.active)
    }
}
