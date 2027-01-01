//! The crash-recovery state of one session: its records, its pending decisions,
//! and the ordered file work of both.
//!
//! Each file-backed buffer has one lane. A lane runs at most one job at a time
//! and keeps one waiting [`Step`], so later requests merge into it instead of
//! queueing. Every file operation, also taking and releasing a lock, runs in a
//! job on the recovery worker lane. See `docs/files.md`.

use std::collections::BTreeMap;
use std::error;
use std::io;
use std::mem;
use std::path::PathBuf;

use kvim_path::FileLocation;
use kvim_workspace::{
    BufferId, Buffers, DurableOutcome, FileBuffer, OpenedRecovery, Protection, RECOVERY_NAMES_MAX,
    RecoveryBaseline, RecoveryError, RecoveryHandle, RecoveryRecord, RecoveryRefusal, RecoveryScan,
    RecoveryText, UndecidedRecord,
};

use super::effect::{Effects, Step as EffectStep};
use super::env::Env;
use super::large_file::LargeFiles;
use super::out::Sinks;
use super::{MessageLevel, Redraw};
use crate::embed::{EditorInstanceId, EventReservation};

/// The name of one failed crash-recovery checkpoint.
pub(crate) const JOB_RECOVERY: &str = "recovery checkpoint";

/// What one step does to the record of the session.
#[derive(Clone, Debug)]
pub(super) enum Change {
    Keep,
    Write(Box<RecoveryText>),
    Delete,
}

/// A restore or a discard that waits for its file work.
#[derive(Clone, Debug)]
pub(super) struct Deciding {
    pub(super) identity: RecoveryIdentity,
    pub(super) kind: RecoveryDecision,
    pub(super) listed: UndecidedRecord,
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
    pub(super) const fn buffer(self) -> Option<BufferId> {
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
    pub(super) moved_from: Option<PathBuf>,
    pub(super) decision: Option<Deciding>,
    pub(super) change: Change,
    /// `:recover` lists the records again.
    pub(super) scan: bool,
    /// The buffer is gone, so the job releases the name.
    pub(super) close: bool,
}

impl Step {
    pub(super) fn keep(target: PathBuf) -> Self {
        Self {
            target,
            moved_from: None,
            decision: None,
            change: Change::Keep,
            scan: false,
            close: false,
        }
    }

    /// Merges a newer request into this one.
    pub(super) fn absorb(mut self, newer: Self) -> Self {
        self.target = newer.target;
        self.moved_from = self.moved_from.or(newer.moved_from);
        self.decision = self.decision.or(newer.decision);
        if !matches!(newer.change, Change::Keep) {
            self.change = newer.change;
        }
        self.scan |= newer.scan;
        self.close |= newer.close;
        self
    }
}

#[derive(Debug, Default)]
#[expect(
    clippy::large_enum_variant,
    reason = "each lane holds one activity that changes state in place, so the size gap costs no copy"
)]
pub(super) enum Activity {
    #[default]
    Idle,
    /// The job that runs, kept for a retry.
    Running(Step),
    /// A failed step waits until a newer request permits one retry.
    Paused,
}

#[derive(Debug)]
pub(super) struct Lane {
    pub(super) handle: RecoveryHandle,
    pub(super) pending: Option<Step>,
    pub(super) activity: Activity,
    saturation_reported: bool,
    /// The message about an unprotected buffer showed once.
    pub(super) warned: bool,
}

impl Lane {
    pub(super) fn new(handle: RecoveryHandle) -> Self {
        Self {
            handle,
            pending: None,
            activity: Activity::Idle,
            saturation_reported: false,
            warned: false,
        }
    }

    pub(super) fn request(&mut self, step: Step) {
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
pub(super) struct Candidate {
    pub(super) serial: u64,
    pub(super) listed: UndecidedRecord,
    pub(super) event_pending: bool,
    /// The event slot of a decision that waits for its file work.
    pub(super) deciding: Option<EventReservation>,
}

/// Whether the editor still has to ask about the records of one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Ask {
    /// The buffer asks when it holds the focus. `total` is the number of
    /// records at the start of this round of questions. The position of a
    /// question follows from it and from the list.
    Due { total: usize },
    /// A discard runs. The round goes on when it succeeds.
    Discarding { total: usize },
    /// The user answered, or kvim could not ask. `:recover` asks again.
    Done,
}

/// The undecided records of one buffer, newest first.
#[derive(Debug)]
pub(super) struct Listing {
    pub(super) ask: Ask,
    pub(super) records: Vec<Candidate>,
}

/// The bounded recovery state of the loaded buffers.
#[derive(Debug, Default)]
pub(super) struct RecoveryState {
    pub(super) lanes: BTreeMap<RecoveryLane, Lane>,
    pub(super) candidates: BTreeMap<BufferId, Listing>,
    /// The number of candidates that this session listed.
    pub(super) listed: u64,
    /// The number of the next detached lane.
    detached: u32,
    /// The injected directory of the persistent undo files and the recovery
    /// records. A session without it writes and reads neither.
    pub(super) state_directory: Option<PathBuf>,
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
            scan: None,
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
            result.scan = step.scan.then(|| handle.claim());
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
    scan: Option<io::Result<RecoveryScan>>,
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
    pub(super) buffer: BufferId,
    pub(super) serial: u64,
    pub(super) path: FileLocation,
}

impl RecoveryIdentity {
    /// Returns the editor that owns the candidate.
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }

    /// Returns the bounded contained target path.
    pub const fn path(&self) -> &FileLocation {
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
    /// The record holds the changes of a large file, whose file is gone or
    /// did not load completely. The changes need the file text (D-046).
    BaselineChanged,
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

pub(super) fn status_of(file: &FileBuffer, listed: &UndecidedRecord) -> RecoveryStatus {
    let baseline = file.recovery_baseline();
    if baseline == listed.record().baseline() {
        RecoveryStatus::Current
    } else if *baseline == RecoveryBaseline::Missing {
        RecoveryStatus::FileGone
    } else {
        RecoveryStatus::FileChanged
    }
}

impl RecoveryState {
    /// Reports whether the buffer still asks about this record, which is the
    /// newest one that it lists.
    pub(super) fn asks_about(&self, identity: &RecoveryIdentity) -> bool {
        self.candidates
            .get(&identity.buffer)
            .is_some_and(|listing| {
                matches!(listing.ask, Ask::Due { .. })
                    && listing
                        .records
                        .iter()
                        .all(|candidate| candidate.deciding.is_none())
                    && listing
                        .records
                        .first()
                        .is_some_and(|candidate| candidate.serial == identity.serial)
            })
    }
}

/// What the lanes of the recovery state read and write besides their own state.
pub(super) struct RecoveryCx<'a> {
    /// What the host gave the editor.
    pub(super) env: &'a Env,
    /// The loaded buffers, whose files the lanes follow.
    pub(super) buffers: &'a Buffers,
    /// Where the lanes report.
    pub(super) out: &'a mut Sinks,
    /// The files of the large buffers, whose checkpoints read pages.
    pub(super) large: &'a LargeFiles,
}

/// What the recovery state needs from the coordinator after one job.
#[derive(Debug)]
pub(super) enum RecoveryEffect {
    /// A restore ended its file work. The coordinator replaces the buffer text,
    /// then calls [`RecoveryState::finish_restore`] to publish the outcome.
    Restore {
        /// The record that the user restores.
        identity: RecoveryIdentity,
        /// The record whose text replaces the buffer text.
        record: RecoveryRecord,
    },
}

/// Writes one failed recovery step to the log, with its causes.
pub(super) fn record_error(out: &mut Sinks, error: &dyn error::Error) {
    let mut report = format!("failed: {error}");
    let mut source = error.source();
    while let Some(error) = source {
        report.push_str(": ");
        report.push_str(&error.to_string());
        source = error.source();
    }
    out.job(JOB_RECOVERY, MessageLevel::Warning, &report);
}

/// Tells the user that a file holds the largest number of records.
pub(super) fn warn_unprotected(out: &mut Sinks, name: &str) {
    out.message(
        format!(
            "{name} holds {RECOVERY_NAMES_MAX} recovery records; new edits have no crash \
             protection until you restore or discard one with :recover"
        ),
        MessageLevel::Warning,
    );
}

impl RecoveryState {
    /// Queues the record change that the current buffer text needs: its
    /// checkpoint while it is modified, and the deletion once it is clean.
    pub(super) fn queue_checkpoint(&mut self, buffer: BufferId, cx: &mut RecoveryCx<'_>) {
        if !cx.env.settings.files.recovery_enabled {
            return;
        }
        let Some(file) = cx.buffers.get(buffer) else {
            return;
        };
        let (Some(state_directory), Some(target)) = (self.state_directory.as_ref(), file.target())
        else {
            return;
        };
        if cx.large.restores.holds(buffer) {
            // The adopted record keeps its changes until the restore ends.
            return;
        }
        let change = if file.is_modified() {
            // The snapshot shares the text, and the worker finds the change.
            // A large file reads the pages of its change there (D-046).
            let baseline = file.recovery_baseline().clone();
            let record = match file.recovery_base() {
                Some(base) => {
                    // Behind an undo across a save the text reads an older
                    // file than its baseline. No change leads from one to the
                    // other without a read of both files, so no record is kept.
                    let base_file = base.paged_text().map(|paged| paged.file_number());
                    let text_file = file.text().paged_text().map(|paged| paged.file_number());
                    if base_file != text_file {
                        return;
                    }
                    let Some(text) = cx.large.checkpoint_text(buffer, file.text()) else {
                        return;
                    };
                    RecoveryText::large(target, baseline, &text, base)
                }
                None if file.text().is_large() => return,
                None => RecoveryText::new(target, baseline, file.text()),
            };
            match record {
                Ok(record) => Change::Write(Box::new(record)),
                Err(error) => {
                    record_error(cx.out, &error);
                    return;
                }
            }
        } else {
            Change::Delete
        };
        let target = target.as_path().to_path_buf();
        let lane = self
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
    pub(super) fn queue_rename(
        &mut self,
        buffer: BufferId,
        from: PathBuf,
        cx: &mut RecoveryCx<'_>,
    ) {
        self.queue_checkpoint(buffer, cx);
        let (Some(lane), Some(target)) = (
            self.lanes.get_mut(&RecoveryLane::Buffer(buffer)),
            cx.buffers.get(buffer).and_then(FileBuffer::target),
        ) else {
            return;
        };
        lane.request(Step {
            moved_from: Some(from),
            ..Step::keep(target.as_path().to_path_buf())
        });
    }

    /// Moves the undecided records of a renamed file that no buffer holds.
    pub(super) fn queue_move(&mut self, from: PathBuf, to: PathBuf, env: &Env) {
        if !env.settings.files.recovery_enabled {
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
    pub(super) fn discard_open(&mut self, opened: Option<Box<OpenedRecovery>>, target: PathBuf) {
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
        let key = RecoveryLane::Detached(self.detached);
        // The number stays inside the bits that the runtime slot keeps.
        self.detached = (self.detached + 1) & (u32::MAX >> 1);
        let mut lane = Lane::new(handle);
        lane.request(step);
        self.lanes.insert(key, lane);
    }

    /// Deletes the record of one buffer and releases its name, for a buffer
    /// that closes or whose changes the user discards with the editor.
    ///
    /// The undecided records stay.
    pub(super) fn close(&mut self, buffer: BufferId, buffers: &Buffers) {
        if let Some(listing) = self.candidates.get_mut(&buffer) {
            listing.ask = Ask::Done;
            listing
                .records
                .retain(|candidate| candidate.deciding.is_some());
        }
        let Some(target) = buffers
            .get(buffer)
            .and_then(FileBuffer::target)
            .map(|target| target.as_path().to_path_buf())
        else {
            return;
        };
        if let Some(lane) = self.lanes.get_mut(&RecoveryLane::Buffer(buffer)) {
            lane.handle.close_soon();
            lane.request(Step {
                change: Change::Delete,
                close: true,
                ..Step::keep(target)
            });
        }
    }

    /// Reports whether a crash-recovery record holds the text of one modified
    /// buffer, once the queued checkpoint work ends.
    pub(super) fn keeps_record(&self, buffer: BufferId, buffers: &Buffers) -> bool {
        buffers.get(buffer).is_some()
            && self
                .lanes
                .get(&RecoveryLane::Buffer(buffer))
                .is_some_and(|lane| !lane.warned)
    }

    /// Reports whether a lane waits for a worker.
    pub(super) fn has_queued_work(&self) -> bool {
        self.lanes
            .values()
            .any(|lane| matches!(lane.activity, Activity::Idle) && lane.pending.is_some())
    }

    /// Reports whether a lane runs a job.
    pub(super) fn has_submitted_work(&self) -> bool {
        self.lanes
            .values()
            .any(|lane| matches!(lane.activity, Activity::Running(_)))
    }

    /// Takes one queued recovery job exactly once.
    pub(super) fn take(&mut self, instance: EditorInstanceId) -> Option<RecoveryCheckpoint> {
        let (&key, lane) = self
            .lanes
            .iter_mut()
            .find(|(_, lane)| matches!(lane.activity, Activity::Idle) && lane.pending.is_some())?;
        let mut step = lane
            .pending
            .take()
            .expect("the search found a waiting step");
        // A decision runs alone. A restore replaces the text, so the change
        // that waits behind it must see that text first.
        if step.decision.is_some()
            && (step.close || step.scan || !matches!(step.change, Change::Keep))
        {
            lane.pending = Some(Step {
                change: mem::replace(&mut step.change, Change::Keep),
                scan: mem::take(&mut step.scan),
                close: mem::take(&mut step.close),
                ..Step::keep(step.target.clone())
            });
        }
        lane.activity = Activity::Running(step.clone());
        Some(RecoveryCheckpoint {
            instance,
            lane: key,
            handle: lane.handle.clone(),
            step,
        })
    }

    /// Applies one completed recovery job.
    ///
    /// Returns `None` when the result belongs to another editor or to no
    /// running job.
    pub(super) fn apply(
        &mut self,
        result: RecoveryCheckpointResult,
        cx: &mut RecoveryCx<'_>,
    ) -> Option<EffectStep<RecoveryEffect>> {
        if result.instance != cx.env.instance {
            return None;
        }
        let key = result.lane;
        let lane = self.lanes.get_mut(&key)?;
        let Activity::Running(step) = mem::take(&mut lane.activity) else {
            return None;
        };
        lane.saturation_reported = false;
        let warn = result.protection == Protection::Unprotected && !lane.warned;
        lane.warned |= warn;
        if step.close {
            self.lanes.remove(&key);
        } else if result.change_failed {
            Self::retain_failed(lane, step.clone());
        }
        for failure in &result.failures {
            record_error(cx.out, failure);
        }
        for (old, new) in result.moved {
            if let Some(candidate) = key
                .buffer()
                .and_then(|buffer| self.candidates.get_mut(&buffer))
                .and_then(|listing| {
                    listing
                        .records
                        .iter_mut()
                        .find(|candidate| candidate.listed == old)
                })
            {
                candidate.listed = new;
            }
        }
        let mut redraw = Redraw::Skipped;
        let name = key
            .buffer()
            .and_then(|buffer| cx.buffers.get(buffer))
            .map(|file| file.name().to_owned());
        if warn && let Some(name) = name {
            warn_unprotected(cx.out, &name);
            redraw = Redraw::Needed;
        }
        if let Some(scan) = result.scan
            && let Some(buffer) = key.buffer()
        {
            redraw = redraw.or(self.finish_recover(buffer, scan, cx));
        }
        let mut effects = Effects::none();
        if let Some(deciding) = step.decision {
            match result.decision {
                Some(outcome) => {
                    let done = self.finish_decision(deciding, outcome, cx);
                    redraw = redraw.or(done.redraw);
                    effects = done.effects;
                }
                // The record did not move to the path of the buffer.
                None => {
                    self.settle(&deciding.identity, Err(RecoveryRefused::Failed), cx);
                    redraw = Redraw::Needed;
                }
            }
        }
        Some(EffectStep { redraw, effects })
    }

    /// Keeps one failed step until a newer request permits one retry. A newer
    /// deletion or close runs at once.
    fn retain_failed(lane: &mut Lane, failed: Step) {
        let failed = Step {
            moved_from: None,
            decision: None,
            scan: false,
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
    pub(super) fn refuse(
        &mut self,
        checkpoint: RecoveryCheckpoint,
        failure: RecoverySubmissionFailure,
        cx: &mut RecoveryCx<'_>,
    ) -> Redraw {
        let Some(lane) = self.lanes.get_mut(&checkpoint.lane) else {
            return Redraw::Skipped;
        };
        match failure {
            RecoverySubmissionFailure::Saturated => {
                lane.activity = Activity::Idle;
                lane.pending = Some(match lane.pending.take() {
                    Some(newer) => checkpoint.step.absorb(newer),
                    None => checkpoint.step,
                });
                if !mem::replace(&mut lane.saturation_reported, true) {
                    cx.out.job(
                        JOB_RECOVERY,
                        MessageLevel::Warning,
                        "the worker service accepted no job",
                    );
                }
                Redraw::Skipped
            }
            RecoverySubmissionFailure::Cancelled => {
                self.fail(checkpoint.lane, "the recovery checkpoint was cancelled", cx)
            }
        }
    }

    /// Retains the newest step after an accepted runtime job fails.
    pub(super) fn fail(
        &mut self,
        key: RecoveryLane,
        reason: &'static str,
        cx: &mut RecoveryCx<'_>,
    ) -> Redraw {
        let Some(lane) = self.lanes.get_mut(&key) else {
            return Redraw::Skipped;
        };
        let Activity::Running(step) = mem::take(&mut lane.activity) else {
            return Redraw::Skipped;
        };
        let decision = step.decision.clone();
        Self::retain_failed(lane, step);
        cx.out.job(JOB_RECOVERY, MessageLevel::Warning, reason);
        let Some(deciding) = decision else {
            return Redraw::Skipped;
        };
        self.settle(&deciding.identity, Err(RecoveryRefused::Failed), cx);
        cx.out.reduction.events.request_redraw();
        Redraw::Needed
    }

    /// Lists every undecided record, newest first for each file.
    pub(super) fn candidates(
        &self,
        instance: EditorInstanceId,
        buffers: &Buffers,
    ) -> Vec<(RecoveryIdentity, RecoveryStatus)> {
        self.candidates
            .iter()
            .filter_map(|(&buffer, listing)| Some((buffer, buffers.get(buffer)?, listing)))
            .flat_map(|(buffer, file, listing)| {
                listing.records.iter().filter_map(move |candidate| {
                    Some((
                        RecoveryIdentity {
                            instance,
                            buffer,
                            serial: candidate.serial,
                            path: file.target()?.location(),
                        },
                        status_of(file, &candidate.listed),
                    ))
                })
            })
            .collect()
    }

    /// Publishes the candidates that no event announced yet.
    pub(super) fn publish_pending_events(
        &mut self,
        instance: EditorInstanceId,
        buffers: &Buffers,
        out: &mut Sinks,
    ) {
        let mut candidates = self
            .candidates
            .values()
            .flat_map(|listing| &listing.records);
        if !candidates.any(|candidate| candidate.event_pending) {
            return;
        }
        let listed = self.candidates(instance, buffers);
        for (identity, status) in listed {
            let Some(candidate) = self
                .candidates
                .get_mut(&identity.buffer)
                .and_then(|listing| {
                    listing
                        .records
                        .iter_mut()
                        .find(|candidate| candidate.serial == identity.serial)
                })
                .filter(|candidate| candidate.event_pending)
            else {
                continue;
            };
            out.reduction.events.note_recovery(identity, status);
            candidate.event_pending = false;
        }
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
