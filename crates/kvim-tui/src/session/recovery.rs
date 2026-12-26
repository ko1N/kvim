//! The crash-recovery state of one session: its records, its pending decisions,
//! and the ordered file work of both.
//!
//! Each file-backed buffer has one lane. A lane runs at most one job at a time
//! and keeps one waiting [`Step`], so later requests merge into it instead of
//! queueing. Every file operation, also taking and releasing a lock, runs in a
//! job on the recovery worker lane. See `docs/files.md`.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_input::Mode;
use kvim_path::WorktreeRelativePath;
use kvim_workspace::{
    BufferId, DurableOutcome, FileBuffer, OpenedRecovery, Protection, RECOVERY_NAMES_MAX,
    RecoveryBaseline, RecoveryError, RecoveryHandle, RecoveryRecord, RecoveryRefusal, RecoveryScan,
    UndecidedRecord, render_content,
};

use super::recovery_question::{QuestionForm, QuestionInput, RecoveryQuestion};
use super::{BufferAnalysis, MessageLevel, OpenQuestion, Redraw, RunState, Session};
use crate::chrome::shell_areas;
use crate::embed::{EditorAccess, EditorEvent, EditorInstanceId, EventReservation};

/// The name of one failed crash-recovery checkpoint.
pub(crate) const JOB_RECOVERY: &str = "recovery checkpoint";

/// The message of a window that can show neither form of the question.
const TOO_SMALL: &str = "the window is too small to ask; enlarge it and use :recover";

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
    /// `:recover` lists the records again, up to this text size.
    scan: Option<u64>,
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
            scan: None,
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
        self.scan = newer.scan.or(self.scan);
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

/// Whether the editor still has to ask about the records of one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ask {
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
struct Listing {
    ask: Ask,
    records: Vec<Candidate>,
}

/// The bounded recovery state of the loaded buffers.
#[derive(Debug, Default)]
pub(super) struct Recovery {
    pub(super) lanes: BTreeMap<RecoveryLane, Lane>,
    candidates: BTreeMap<BufferId, Listing>,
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
            result.scan = step.scan.map(|max| handle.claim(max));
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

impl Recovery {
    /// Reports whether the buffer still asks about this record, which is the
    /// newest one that it lists.
    fn asks_about(&self, identity: &RecoveryIdentity) -> bool {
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
        let announce = !self.presentation.recovery_question_embedded();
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
            && !std::mem::replace(&mut lane.warned, true)
        {
            self.warn_unprotected(&name);
            reported = true;
        }
        reported
    }

    /// Reads the records of the active file again, for `:recover`.
    pub(super) fn recover_active(&mut self) -> Redraw {
        let buffer = self.active;
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let (true, Some(state_directory), Some(target)) = (
            self.settings.files.recovery_enabled && self.access != EditorAccess::ViewOnly,
            self.state_directory.as_ref(),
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
                scan: Some(self.settings.files.recovery_max_bytes),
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
        let areas = shell_areas(self.area, self.presentation);
        let mut redraw = Redraw::Skipped;
        match &self.confirmation {
            Some(OpenQuestion::Confirm(_)) => return redraw,
            Some(OpenQuestion::Recovery(question)) => {
                let identity = question.identity();
                let stands = identity.buffer == self.active && self.recovery.asks_about(identity);
                if stands && question.form(areas.body, areas.message) != QuestionForm::TooSmall {
                    return redraw;
                }
                self.confirmation = None;
                self.sync_context();
                redraw = Redraw::Needed;
            }
            None => {}
        }
        let free = self.presentation.recovery_question_embedded()
            && self.run == RunState::Running
            && self.prompt.is_none()
            && self.picker.is_none()
            && !self.review_open
            && !self.sidebar_has_focus()
            && self.editing.mode() == Mode::Normal
            && self.resolver.snapshot().phases.is_idle()
            && !self.holds_input()
            && !self.replays_input();
        if free && let Some(question) = self.next_recovery_question() {
            if question.form(areas.body, areas.message) == QuestionForm::TooSmall {
                self.stop_asking(self.active);
                self.set_message(TOO_SMALL, MessageLevel::Warning);
            } else {
                self.confirmation = Some(OpenQuestion::Recovery(question));
                self.sync_context();
            }
            redraw = Redraw::Needed;
        }
        self.note_redraw(redraw);
        redraw
    }

    /// Returns the question about the newest record of the focused buffer.
    fn next_recovery_question(&self) -> Option<RecoveryQuestion> {
        let listing = self.recovery.candidates.get(&self.active)?;
        let Ask::Due { total } = listing.ask else {
            return None;
        };
        let position = total.saturating_sub(listing.records.len()) + 1;
        let first = listing.records.first()?;
        let file = self.buffers.get(self.active)?;
        let identity = RecoveryIdentity {
            instance: self.instance,
            buffer: self.active,
            serial: first.serial,
            path: file.target()?.relative_path().clone(),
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

    /// Reports whether the recovery question waits for the frame that shows it.
    ///
    /// Input that the shell reads before that frame cannot answer it.
    pub(crate) fn recovery_question_awaits_frame(&self) -> bool {
        matches!(
            &self.confirmation,
            Some(OpenQuestion::Recovery(question)) if question.awaits_frame()
        )
    }

    /// Takes the decision of the open question.
    pub(super) fn answer_recovery(&mut self, input: QuestionInput) -> Redraw {
        let decision = match input {
            QuestionInput::Answered(decision) => decision,
            QuestionInput::Moved => return Redraw::Needed,
            QuestionInput::Ignored => return Redraw::Skipped,
        };
        let Some(OpenQuestion::Recovery(question)) = self.confirmation.take() else {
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
        if let Some(listing) = self.recovery.candidates.get_mut(&buffer) {
            listing.ask = Ask::Done;
            listing
                .records
                .retain(|candidate| candidate.deciding.is_some());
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

    /// Reports whether a crash-recovery record holds the text of one modified
    /// buffer, once the queued checkpoint work ends.
    pub(super) fn keeps_recovery_record(&self, buffer: BufferId) -> bool {
        let fits = self.buffers.get(buffer).is_some_and(|file| {
            render_content(file.text()).len() as u64 <= self.settings.files.recovery_max_bytes
        });
        fits && self
            .recovery
            .lanes
            .get(&RecoveryLane::Buffer(buffer))
            .is_some_and(|lane| !lane.warned)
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
        if step.decision.is_some()
            && (step.close || step.scan.is_some() || !matches!(step.change, Change::Keep))
        {
            lane.pending = Some(Step {
                change: std::mem::replace(&mut step.change, Change::Keep),
                scan: step.scan.take(),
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
            .and_then(|buffer| self.buffers.get(buffer))
            .map(|file| file.name().to_owned());
        if warn && let Some(name) = name {
            self.warn_unprotected(&name);
            redraw = Redraw::Needed;
        }
        if let Some(scan) = result.scan
            && let Some(buffer) = key.buffer()
        {
            redraw = redraw.or(self.finish_recover(buffer, scan));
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
        redraw = redraw.or(self.reconcile_recovery_question());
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
            scan: None,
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
        let Some(deciding) = decision else {
            return Redraw::Skipped;
        };
        self.settle_decision(&deciding.identity, Err(RecoveryRefused::Failed));
        self.events.request_redraw();
        Redraw::Needed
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
            .filter_map(|(&buffer, listing)| Some((buffer, self.buffers.get(buffer)?, listing)))
            .flat_map(|(buffer, file, listing)| {
                listing.records.iter().filter_map(move |candidate| {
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
        let mut candidates = self
            .recovery
            .candidates
            .values()
            .flat_map(|listing| &listing.records);
        if !candidates.any(|candidate| candidate.event_pending) {
            return;
        }
        let listed = self.recovery_candidates();
        for (identity, status) in listed {
            let Some(candidate) = self
                .recovery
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
        let slot = self
            .events
            .reserve()
            .map_err(|_| RecoveryDecisionError::Saturated)?;
        // A decision ends the question of this buffer. A successful discard
        // asks again about the next record.
        listing.ask = match listing.ask {
            Ask::Due { total } if decision == RecoveryDecision::Discard => {
                Ask::Discarding { total }
            }
            Ask::Due { .. } | Ask::Discarding { .. } | Ask::Done => Ask::Done,
        };
        if decision == RecoveryDecision::Defer {
            self.events.commit(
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
            .find(|identity| identity.buffer == self.active)
    }
}
