//! The `impl Session` part of the restore of a large recovery record.
//!
//! The record holds changes and no text (D-046). A whole buffer replays them
//! at once. A large buffer waits for its load, and then a worker replays them.
//! A change over other text keeps the lines of the user and marks them as a
//! conflict, as a merge of follow mode does.

use std::collections::BTreeMap;

use kvim_core::TextBuffer;
use kvim_workspace::{BufferId, LargeReplay, RecoveryRecord};

use super::super::large_file::LargeJob;
use super::super::large_restore::{RestoreResult, replay_into};
use super::super::recovery::{RecoveryIdentity, RecoveryRefused};
use super::super::{MessageLevel, Redraw, Session};

/// The note of a restore whose changes all met their replaced text.
const RESTORED_NOTE: &str = "u brings the disk text back";

impl Session {
    /// Replays the changes of a large record over one buffer. A large buffer
    /// gets a job for a worker, and the outcome follows its result.
    pub(in crate::session) fn restore_large_recovery(
        &mut self,
        identity: RecoveryIdentity,
        record: &RecoveryRecord,
    ) -> Redraw {
        let buffer = identity.buffer;
        let Some(file) = self.buffers.get_mut(buffer) else {
            return self.refuse_large_restore(&identity, RecoveryRefused::BufferClosed);
        };
        if file.text().is_large() {
            self.large
                .restores
                .queue(buffer, identity, record.changes());
            return Redraw::Needed;
        }
        // The file fell below the threshold, so its text is in memory.
        let before = file.text().snapshot();
        match replay_into(file.text_mut(), record.changes()) {
            Ok(replay) => self.finish_replay(buffer, &identity, &replay, before),
            Err(_) => self.refuse_large_restore(&identity, RecoveryRefused::Failed),
        }
    }

    /// Takes the replay of a restore whose buffer loaded completely, while
    /// no read of pages runs.
    pub(in crate::session) fn take_large_restore_job(&mut self) -> Option<LargeJob> {
        // A load that ended early leaves no file text for the changes.
        for buffer in self.large.restores.waiting() {
            if self.large.is_read_only(buffer)
                && let Some(identity) = self.large.restores.fail(buffer)
            {
                self.set_message(
                    "the changes were not restored, because the file did not load completely; \
                     the recovery record is kept",
                    MessageLevel::Warning,
                );
                let _ = self.refuse_large_restore(&identity, RecoveryRefused::BaselineChanged);
            }
        }
        let ready: BTreeMap<BufferId, _> = self
            .large
            .restores
            .waiting()
            .into_iter()
            .filter_map(|buffer| {
                let text = self.buffers.get(buffer)?.text().clone();
                Some((buffer, (text, self.visible_text(buffer))))
            })
            .collect();
        let job = self
            .large
            .take_restore_job(|buffer| ready.get(&buffer).cloned())?;
        Some(LargeJob::Restore(Box::new(job)))
    }

    /// Applies the result of one replay while the buffer still has the
    /// revision of the job. A changed buffer replays again.
    pub(in crate::session) fn apply_large_restore(&mut self, result: RestoreResult) -> Redraw {
        let RestoreResult {
            buffer,
            revision,
            restored,
            pages,
        } = result;
        self.large.restores.again(Some(buffer));
        let Some(file) = self.buffers.get_mut(buffer) else {
            return Redraw::Skipped;
        };
        if file.text().edit_revision() != revision {
            return Redraw::Skipped;
        }
        let Ok((mut text, replay)) = restored else {
            // A page did not read. The adopted record stays as it is.
            let Some(identity) = self.large.restores.fail(buffer) else {
                return Redraw::Skipped;
            };
            let name = file.name().to_owned();
            self.set_message(
                format!("the changes of {name} could not be restored: its file did not read"),
                MessageLevel::Warning,
            );
            return self.refuse_large_restore(&identity, RecoveryRefused::Failed);
        };
        let before = file.text().snapshot();
        text.pin_all();
        *file.text_mut() = text;
        if let Some(pages) = pages {
            self.large.pin_pages(buffer, pages);
        }
        let Some(identity) = self.large.restores.finish(buffer) else {
            return Redraw::Needed;
        };
        self.finish_replay(buffer, &identity, &replay, before)
    }

    /// Reports one replay that changed the text, and settles its decision.
    fn finish_replay(
        &mut self,
        buffer: BufferId,
        identity: &RecoveryIdentity,
        replay: &LargeReplay,
        before: TextBuffer,
    ) -> Redraw {
        let note = match (replay.conflicts.len(), replay.stopped) {
            (0, false) => RESTORED_NOTE.to_owned(),
            (conflicts, false) => {
                format!("{conflicts} changes met other text and keep your lines as conflicts")
            }
            (_, true) => format!(
                "{} changes applied, and the next one did not fit the file",
                replay.applied
            ),
        };
        self.after_restored_text(buffer, &note);
        self.record_conflicts(buffer, &replay.conflicts, before, None);
        let (state, mut cx) = self.recovery_parts();
        state.finish_restore(identity, &mut cx);
        Redraw::Needed
    }

    /// Publishes a refused restore of a large record.
    fn refuse_large_restore(
        &mut self,
        identity: &RecoveryIdentity,
        refused: RecoveryRefused,
    ) -> Redraw {
        let (state, mut cx) = self.recovery_parts();
        state.refuse_restore(identity, refused, &mut cx);
        Redraw::Needed
    }

    /// Ends the restore of a closed buffer.
    pub(in crate::session) fn forget_large_restore(&mut self, buffer: BufferId) {
        if let Some(identity) = self.large.restores.finish(buffer) {
            let _ = self.refuse_large_restore(&identity, RecoveryRefused::BufferClosed);
        }
    }
}

#[cfg(test)]
#[path = "large_restore_tests.rs"]
mod tests;
