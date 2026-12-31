//! The `impl Session` part of tree_change (D-039).
//!
//! The functions of this file need the coordinator: the buffers, the windows,
//! the editing state, the language state, or the recovery lanes next to the
//! file state. The types live in `tree_change.rs`.

use std::path::{Path, PathBuf};

use kvim_workspace::{
    BufferId, DurableOutcome, ExternalChange, FileBuffer, MutationError, MutationOutcome,
    Overwrite, ReplacedBuffer, TakenDestination, WriteNotice,
};

use crate::embed::EditorEvent;
use crate::session::confirm::OpenQuestion;
use crate::session::file_ops::BlockingFile;
use crate::session::file_ops::reload::ReloadOrigin;
use crate::session::sidebar::TreeMutationQueueRefusal;
use crate::session::{
    ConfirmedAction, EditorAccess, LanguageRequest, MessageLevel, PendingFile, Redraw, Refusal,
    SaveWait, Session, TreeChange, TreeRefusal, UnconfirmedWrite,
};

#[allow(unused_imports, reason = "the unit file holds the types of this part")]
use crate::session::tree_change::*;

impl Session {
    /// Requests one staged change of the tree, or reports the refusal.
    ///
    /// The change destroys no entry that holds a destination. A taken
    /// destination returns as one refusal, which opens the question of the
    /// overwrite. See `docs/files.md`.
    pub(super) fn start_tree_mutation(
        &mut self,
        staged: Result<TreeChange, TreeRefusal>,
    ) -> Redraw {
        match staged {
            Ok(change) => self.queue_tree_mutation(change, Overwrite::Refuse),
            Err(refusal) => {
                self.set_message(refusal.message(), MessageLevel::Warning);
                Redraw::Needed
            }
        }
    }

    /// Requests the change that one confirmed overwrite approved.
    ///
    /// The request names every destination that loses its entry, so the worker
    /// replaces exactly the entries that the question named.
    pub(super) fn start_tree_overwrite(
        &mut self,
        change: TreeChange,
        destinations: Vec<TakenDestination>,
    ) -> Redraw {
        debug_assert!(
            !destinations.is_empty(),
            "a question of an overwrite names at least one destination"
        );
        self.queue_tree_mutation(change, Overwrite::Replace(destinations))
    }

    /// Requests one change and reports a refusal on the message line.
    pub(super) fn queue_tree_mutation(
        &mut self,
        change: TreeChange,
        overwrite: Overwrite,
    ) -> Redraw {
        match self.request_tree_change(change, overwrite) {
            Ok(()) => Redraw::Needed,
            Err(TreeMutationQueueRefusal::ViewOnly) => self.refuse(Refusal::ViewOnly),
            Err(TreeMutationQueueRefusal::Tree(refusal)) => {
                self.set_message(refusal.message(), MessageLevel::Warning);
                Redraw::Needed
            }
        }
    }

    /// Starts one change, or holds it behind the earlier file operations.
    pub(super) fn request_tree_change(
        &mut self,
        change: TreeChange,
        overwrite: Overwrite,
    ) -> Result<(), TreeMutationQueueRefusal> {
        if self.env.access == EditorAccess::ViewOnly {
            return Err(TreeMutationQueueRefusal::ViewOnly);
        }
        let busy = Err(TreeMutationQueueRefusal::Tree(TreeRefusal::Busy));
        if self.sidebar.tree.pending_mutation().is_some()
            || matches!(
                self.files.waiting.blocking,
                Some(BlockingFile::TreeChange { .. })
            )
        {
            return busy;
        }
        if !self.files.activity.is_busy()
            && self.save_behind_format().is_none()
            && !self.asks_about_result()
        {
            return self.start_tree_change(change, overwrite);
        }
        if self.files.waiting.blocking.is_some() {
            return busy;
        }
        self.files.waiting.blocking = Some(BlockingFile::TreeChange { change, overwrite });
        Ok(())
    }

    /// Reserves the event and hands one change to the worker.
    fn start_tree_change(
        &mut self,
        change: TreeChange,
        overwrite: Overwrite,
    ) -> Result<(), TreeMutationQueueRefusal> {
        // The mutation owns the slot of its `WorkspaceChanged` fact before the
        // filesystem sees it. See `docs/embedding.md`.
        let slot = self.out.reduction.events.reserve();
        // The worker validates the operation against the loaded buffers, so it
        // receives the complete list with the request.
        let buffers = self.buffers.open_buffers(&self.env.root);
        let (kind, entry) = ChangeKind::of(&change.operation);
        let name = entry
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let path = self.env.root.as_path().join(entry);
        let notice = WriteNotice::default();
        if let Err(refusal) =
            self.sidebar
                .tree
                .start_mutation(change, overwrite, buffers, notice.clone())
        {
            self.out.reduction.events.release(slot);
            return Err(TreeMutationQueueRefusal::Tree(refusal));
        }
        assert!(
            self.out.reduction.mutation_slot.is_none(),
            "the busy check prevents replacing a live mutation reservation"
        );
        self.out.reduction.mutation_slot = Some(slot);
        self.files.activity.begin(PendingFile::TreeChange {
            kind,
            name,
            path,
            notice,
            wait: SaveWait::Attached,
        });
        Ok(())
    }

    /// Frees the file operation of a change that ended.
    pub(super) fn end_tree_change(&mut self) {
        if matches!(
            self.files.activity.pending(),
            Some(PendingFile::TreeChange { .. })
        ) {
            self.files.activity.end();
        }
    }

    /// Starts what waited for a change that ended.
    pub(super) fn after_tree_change(&mut self) -> Redraw {
        let redraw = self.start_waiting();
        self.start_discards();
        if self.files.reload_due {
            self.start_watch_reload();
        }
        redraw.or(self.reconcile_recovery_question())
    }

    /// Lets the keys go on while the change still runs.
    pub(in crate::session) fn release_tree_change(&mut self) -> Redraw {
        let mut text = None;
        if let Some(PendingFile::TreeChange {
            kind,
            name,
            wait,
            notice,
            ..
        }) = self.files.activity.pending_mut()
        {
            *wait = SaveWait::Released;
            text = Some(if *kind == ChangeKind::Copy {
                // A copy goes into a staged place, so it can stop before its
                // commit point and remove the staged part (D-024).
                notice.stop();
                format!("kvim asked the copy of {name} to stop")
            } else {
                format!(
                    "kvim stopped waiting; {name} is still being {}",
                    kind.participle()
                )
            });
        }
        self.release_waiting();
        if let Some(text) = text {
            self.set_message(text, MessageLevel::Warning);
        }
        Redraw::Needed
    }

    /// Publishes that a change has no known result, because the editor ends
    /// while it runs.
    pub(in crate::session) fn abandon_tree_change(&mut self) {
        let Some(slot) = self.out.reduction.mutation_slot.take() else {
            return;
        };
        match self.sidebar.tree.pending_mutation() {
            Some(operation) => {
                self.out.reduction.events.commit(
                    slot,
                    EditorEvent::WorkspaceReconciliationRequired { operation },
                );
            }
            None => self.out.reduction.events.release(slot),
        }
    }

    /// Returns the change that runs, and the one that never started, for the
    /// report of the editor's end (D-024).
    ///
    /// The first value belongs before the waiting saves, and the second after
    /// them, so the report follows the order of the requests.
    pub(in crate::session) fn outstanding_changes(
        &self,
    ) -> (Option<UnconfirmedWrite>, Option<UnconfirmedWrite>) {
        let running = match self.files.activity.pending() {
            Some(PendingFile::TreeChange {
                kind, path, notice, ..
            }) => Some(UnconfirmedWrite::change(
                path.clone(),
                kind.participle(),
                (!self.sidebar.tree.holds_unsent_mutation()).then(|| notice.clone()),
            )),
            _ => None,
        };
        // A change that waits for a save, or for the answer of its question
        // about a taken destination, changed nothing.
        let asked = match &self.confirmation.open {
            Some(OpenQuestion::Confirm(confirmation)) => match &confirmation.action {
                ConfirmedAction::Overwrite { change, .. } => Some(change),
                _ => None,
            },
            _ => None,
        };
        let waiting = match &self.files.waiting.blocking {
            Some(BlockingFile::TreeChange { change, .. }) => Some(change),
            _ => asked,
        };
        let waiting = waiting.map(|change| {
            let (kind, entry) = ChangeKind::of(&change.operation);
            let path = self.env.root.as_path().join(entry);
            UnconfirmedWrite::change(path, kind.participle(), None)
        });
        (running, waiting)
    }

    /// Removes the buffer of each file that a move replaced, and returns the
    /// removed ones.
    ///
    /// The worker refused a buffer with unsaved changes. One that the user
    /// edited after `Ctrl-C` released a slow move stays, and its file counts as
    /// changed on disk.
    pub(super) fn drop_replaced_buffers(
        &mut self,
        replaced: &[ReplacedBuffer],
    ) -> Vec<(BufferId, BufferId)> {
        let mut dropped = Vec::new();
        for &ReplacedBuffer { buffer, by } in replaced {
            let moved = self.buffers.get(by).is_some();
            let Some(file) = self.buffers.get_mut(buffer) else {
                continue;
            };
            if file.is_modified() || !moved {
                // Its path holds the moved file now, which can have the size
                // and the time of the replaced one.
                file.forget_identity();
                self.report_external(buffer, ExternalChange::Changed, ReloadOrigin::Watch);
                continue;
            }
            if let Some(path) = self.document_path(buffer) {
                self.queue_language(LanguageRequest::Close { path });
            }
            self.forget_buffer(buffer);
            dropped.push((buffer, by));
        }
        dropped
    }

    /// Shows the surviving buffer in each window of a removed one.
    pub(super) fn show_surviving_buffers(&mut self, dropped: &[(BufferId, BufferId)]) {
        if dropped.is_empty() {
            return;
        }
        for window in self.windows.window_ids() {
            let shown = self.windows.buffer(window);
            let Some(&(_, by)) = dropped.iter().find(|(gone, _)| shown == Some(*gone)) else {
                continue;
            };
            self.windows.set_buffer(window, by);
            self.restart_window_view(window);
        }
        self.follow_focused_window();
        self.reconcile_viewports(None);
    }

    /// Publishes one completed mutation as one visible state change.
    ///
    /// The buffer paths, the affected directories, and the new selection change
    /// together, so no window shows a path that the workspace no longer holds.
    pub(in crate::session) fn publish_mutation(
        &mut self,
        outcome: DurableOutcome<MutationOutcome, MutationError>,
    ) -> Redraw {
        let slot = self.out.reduction.mutation_slot.take();
        // The pending operation names what the workspace performed, so the
        // fact reads it before the tree releases its request.
        let operation = self.sidebar.tree.pending_mutation();
        let outcome = match outcome {
            DurableOutcome::Committed(outcome) => outcome,
            DurableOutcome::Unchanged(MutationError::Collision { entries }) => {
                self.release_slot(slot);
                return self.report_collision(entries);
            }
            DurableOutcome::Unchanged(error) => {
                self.release_slot(slot);
                self.sidebar.tree.abandon_request();
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
            DurableOutcome::Indeterminate(report) => {
                match (slot, operation) {
                    (Some(slot), Some(operation)) => {
                        self.out.reduction.events.commit(
                            slot,
                            EditorEvent::WorkspaceReconciliationRequired { operation },
                        );
                    }
                    (slot, _) => self.release_slot(slot),
                }
                self.sidebar.tree.abandon_request();
                self.sidebar.tree.refresh_all();
                self.files.reload_due = true;
                self.set_message(
                    format!("workspace change is uncertain: {report}"),
                    MessageLevel::Error,
                );
                return Redraw::Needed;
            }
        };
        match (slot, operation.clone()) {
            // The workspace changed, so its mandatory fact publishes through
            // the slot that the mutation reserved. See `docs/embedding.md`.
            (Some(slot), Some(operation)) => {
                self.out
                    .reduction
                    .events
                    .commit(slot, EditorEvent::WorkspaceChanged { operation });
            }
            (slot, _) => {
                debug_assert!(
                    slot.is_none(),
                    "a queued mutation keeps its operation until its result arrives"
                );
                self.release_slot(slot);
            }
        }
        // The language server holds each document by its path, so the previous
        // path closes before the buffer takes the new one.
        let closed: Vec<PathBuf> = outcome
            .updates
            .iter()
            .filter_map(|update| {
                self.buffers
                    .get(update.buffer)
                    .and_then(FileBuffer::path)
                    .map(Path::to_path_buf)
            })
            .collect();
        let previous: Vec<(BufferId, PathBuf)> = outcome
            .updates
            .iter()
            .filter_map(|update| {
                let path = self.buffers.get(update.buffer)?.path()?;
                Some((update.buffer, path.to_path_buf()))
            })
            .collect();
        // A replaced buffer leaves first, so no two buffers share one path.
        let replaced = self.drop_replaced_buffers(&outcome.replaced);
        self.buffers.apply_path_updates(&outcome.updates);
        self.show_surviving_buffers(&replaced);
        for (buffer, from) in previous {
            self.queue_recovery_rename(buffer, from);
        }
        self.move_unloaded_recovery(&outcome.moved, &outcome.updates);
        for path in closed {
            self.queue_language(LanguageRequest::Close { path });
        }
        for update in &outcome.updates {
            self.language.mark_resync(update.buffer);
        }
        self.sidebar.tree.release_hold();
        self.sidebar.tree.apply_mutation(&outcome);
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "tree_change_tests.rs"]
mod tests;
