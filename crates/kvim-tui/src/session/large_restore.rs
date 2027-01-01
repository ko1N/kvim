//! The restore of a recovery record of a large file.
//!
//! The record holds changes and no text (D-046). A worker replays them over a
//! copy of the buffer and applies their combined transaction as one undo step.
//! The event loop then takes the copy while the buffer still has the revision
//! of the request. A restore waits for the complete load of its buffer, and
//! input waits while its worker runs (D-017).

use std::collections::BTreeMap;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use kvim_core::{BufferRevision, TextBuffer, TextRead, VisibleText};
use kvim_workspace::{BufferId, LargeReplay, RecoveredChange, replay_large_changes};

use super::large_file::{LargeAccess, ReadPages};
use super::recovery::RecoveryIdentity;

/// One restore that a decision of the user started.
#[derive(Debug)]
struct Restore {
    identity: RecoveryIdentity,
    changes: Arc<[RecoveredChange]>,
    /// Whether a worker runs the replay.
    running: bool,
    /// Whether the replay failed. The record of the session then stays as it
    /// is until the buffer closes.
    failed: bool,
}

/// The restores of the large buffers. A buffer has one at most, because its
/// recovery question takes one decision at a time.
#[derive(Debug, Default)]
pub(crate) struct LargeRestores {
    restores: BTreeMap<BufferId, Restore>,
}

/// The replay of one record over a copy of the buffer.
#[derive(Debug)]
pub(crate) struct RestoreJob {
    buffer: BufferId,
    /// The revision of the buffer that the replay starts from.
    revision: BufferRevision,
    text: TextBuffer,
    access: LargeAccess,
    changes: Arc<[RecoveredChange]>,
    /// The lines of the windows, whose pages come back with the result.
    lines: Vec<VisibleText>,
}

/// The result of one [`RestoreJob`].
#[derive(Debug)]
pub(crate) struct RestoreResult {
    pub(crate) buffer: BufferId,
    pub(crate) revision: BufferRevision,
    /// The restored copy with its replay, or `NotResident` when a read failed
    /// or the job was cancelled.
    pub(crate) restored: TextRead<(TextBuffer, LargeReplay)>,
    pub(crate) pages: Option<ReadPages>,
}

impl RestoreJob {
    /// Runs the replay. The call reads pages of the file, so only a worker
    /// calls it. Each page read checks the cancel signal.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> RestoreResult {
        let Self {
            buffer,
            revision,
            mut text,
            access,
            changes,
            lines,
        } = self;
        let (replay, pages) = access.on_worker(
            &mut text,
            cancellation,
            |text| replay_into(text, &changes),
            |_, _| lines,
        );
        RestoreResult {
            buffer,
            revision,
            restored: replay.map(|replay| (text, replay)),
            pages,
        }
    }
}

/// Replays `changes` on a draft of `text` and applies them to `text` as one
/// undo step. A whole text runs it on the event loop, because a rope holds its
/// text in memory.
pub(crate) fn replay_into(
    text: &mut TextBuffer,
    changes: &[RecoveredChange],
) -> TextRead<LargeReplay> {
    let mut draft = text.draft();
    draft.pin_all();
    let replay = replay_large_changes(&mut draft, changes)?;
    if let Ok(Some(transaction)) = draft.applied_transaction() {
        text.pin_all();
        if text.apply(transaction).is_err() {
            return Ok(LargeReplay {
                applied: 0,
                conflicts: Vec::new(),
                stopped: true,
            });
        }
    }
    Ok(replay)
}

impl LargeRestores {
    /// Records the restore of one buffer. Its job starts after the load.
    pub(crate) fn queue(
        &mut self,
        buffer: BufferId,
        identity: RecoveryIdentity,
        changes: &[RecoveredChange],
    ) {
        self.restores.insert(
            buffer,
            Restore {
                identity,
                changes: changes.into(),
                running: false,
                failed: false,
            },
        );
    }

    /// Reports whether a restore of one buffer waits, runs, or failed. Its
    /// recovery record then takes no checkpoint, so the adopted record keeps
    /// its changes.
    pub(crate) fn holds(&self, buffer: BufferId) -> bool {
        self.restores.contains_key(&buffer)
    }

    /// Returns the buffers whose restore waits for a job.
    pub(crate) fn waiting(&self) -> Vec<BufferId> {
        self.restores
            .iter()
            .filter(|(_, restore)| !restore.running && !restore.failed)
            .map(|(buffer, _)| *buffer)
            .collect()
    }

    /// Records that the replay of one buffer failed, and returns its decision.
    pub(crate) fn fail(&mut self, buffer: BufferId) -> Option<RecoveryIdentity> {
        let restore = self.restores.get_mut(&buffer)?;
        restore.running = false;
        restore.failed = true;
        Some(restore.identity.clone())
    }

    /// Reports whether a worker replays a record. Input waits then.
    pub(crate) fn runs(&self) -> bool {
        self.restores.values().any(|restore| restore.running)
    }

    /// Returns the job of the first restore whose buffer `ready` names with
    /// its text and its file, while no restore runs.
    pub(crate) fn take_job(
        &mut self,
        ready: impl Fn(BufferId) -> Option<(TextBuffer, LargeAccess, Vec<VisibleText>)>,
    ) -> Option<RestoreJob> {
        if self.runs() {
            return None;
        }
        let (buffer, restore) = self
            .restores
            .iter_mut()
            .filter(|(_, restore)| !restore.failed)
            .find(|(buffer, _)| ready(**buffer).is_some())?;
        let (text, access, lines) = ready(*buffer)?;
        restore.running = true;
        Some(RestoreJob {
            buffer: *buffer,
            revision: text.edit_revision(),
            text,
            access,
            changes: Arc::clone(&restore.changes),
            lines,
        })
    }

    /// Lets the restore that ran wait for a new job, as when its worker gave
    /// no result or the buffer changed meanwhile.
    pub(crate) fn again(&mut self, buffer: Option<BufferId>) {
        for (_, restore) in self
            .restores
            .iter_mut()
            .filter(|(id, _)| buffer.is_none_or(|buffer| **id == buffer))
        {
            restore.running = false;
        }
    }

    /// Ends the restore of one buffer and returns its decision, unless it
    /// failed and the caller settled it already.
    pub(crate) fn finish(&mut self, buffer: BufferId) -> Option<RecoveryIdentity> {
        self.restores
            .remove(&buffer)
            .filter(|restore| !restore.failed)
            .map(|restore| restore.identity)
    }
}
