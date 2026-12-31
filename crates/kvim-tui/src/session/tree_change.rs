//! The changes of the file tree, which are file operations of the session.
//!
//! A create, delete, rename, copy, or move runs as the one file operation of the
//! editor (D-017). It therefore waits for every earlier save and open, and each
//! later one waits for it, also for an unrelated path: a rule about paths would
//! need the filesystem, which the event loop never reads. Input waits from the
//! request on. A change that runs cannot be taken back, so `Ctrl-C` only drops
//! what follows it (D-023). See `docs/files.md`.

use std::path::Path;

use kvim_workspace::{
    BufferId, ExternalChange, FileOperation, Overwrite, ReplacedBuffer, TakenDestination,
    TransferMode, WriteNotice,
};

use super::confirm::OpenQuestion;
use super::file_ops::BlockingFile;
use super::file_ops::reload::ReloadOrigin;
use super::sidebar::TreeMutationQueueRefusal;
use super::{
    ConfirmedAction, EditorAccess, LanguageRequest, MessageLevel, PendingFile, Redraw, Refusal,
    SaveWait, Session, TreeChange, TreeRefusal, UnconfirmedWrite,
};
use crate::embed::EditorEvent;

/// What one tree change does, as its messages name it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ChangeKind {
    Create,
    Delete,
    Rename,
    Copy,
    Move,
}

impl ChangeKind {
    /// Returns the kind and the first entry of one operation.
    pub(super) fn of(operation: &FileOperation) -> (Self, &Path) {
        let (kind, path) = match operation {
            FileOperation::Create { path, .. } => (Self::Create, Some(path)),
            FileOperation::Delete { paths } => (Self::Delete, paths.first()),
            FileOperation::Rename { from, .. } => (Self::Rename, Some(from)),
            FileOperation::Transfer { mode, sources, .. } => {
                let kind = match mode {
                    TransferMode::Copy => Self::Copy,
                    TransferMode::Move => Self::Move,
                };
                (kind, sources.first())
            }
        };
        (kind, path.map_or(Path::new(""), |path| path.as_path()))
    }

    pub(super) const fn progressive(self) -> &'static str {
        match self {
            Self::Create => "creating",
            Self::Delete => "deleting",
            Self::Rename => "renaming",
            Self::Copy => "copying",
            Self::Move => "moving",
        }
    }

    pub(super) const fn participle(self) -> &'static str {
        match self {
            Self::Create => "created",
            Self::Delete => "deleted",
            Self::Rename => "renamed",
            Self::Copy => "copied",
            Self::Move => "moved",
        }
    }
}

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
            Err(TreeMutationQueueRefusal::Saturated) => self.refuse(Refusal::Saturated),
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
        if self.access == EditorAccess::ViewOnly {
            return Err(TreeMutationQueueRefusal::ViewOnly);
        }
        let busy = Err(TreeMutationQueueRefusal::Tree(TreeRefusal::Busy));
        if self.tree.pending_mutation().is_some()
            || matches!(self.waiting.blocking, Some(BlockingFile::TreeChange { .. }))
        {
            return busy;
        }
        if self.file_pending.is_none()
            && self.save_behind_format().is_none()
            && !self.asks_about_result()
        {
            return self.start_tree_change(change, overwrite);
        }
        if !self.reduction.events.has_free_slot() {
            return Err(TreeMutationQueueRefusal::Saturated);
        }
        if self.waiting.blocking.is_some() {
            return busy;
        }
        self.waiting.blocking = Some(BlockingFile::TreeChange { change, overwrite });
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
        let slot = self
            .reduction
            .events
            .reserve()
            .map_err(|_| TreeMutationQueueRefusal::Saturated)?;
        // The worker validates the operation against the loaded buffers, so it
        // receives the complete list with the request.
        let buffers = self.buffers.open_buffers(&self.root);
        let (kind, entry) = ChangeKind::of(&change.operation);
        let name = entry
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let path = self.root.as_path().join(entry);
        let notice = WriteNotice::default();
        if let Err(refusal) = self
            .tree
            .start_mutation(change, overwrite, buffers, notice.clone())
        {
            self.reduction.events.release(slot);
            return Err(TreeMutationQueueRefusal::Tree(refusal));
        }
        assert!(
            self.reduction.mutation_slot.is_none(),
            "the busy check prevents replacing a live mutation reservation"
        );
        self.reduction.mutation_slot = Some(slot);
        self.file_pending = Some(PendingFile::TreeChange {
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
        if matches!(self.file_pending, Some(PendingFile::TreeChange { .. })) {
            self.file_pending = None;
        }
    }

    /// Starts what waited for a change that ended.
    pub(super) fn after_tree_change(&mut self) -> Redraw {
        let redraw = self.start_waiting();
        self.start_discards();
        if self.reload_due {
            self.start_watch_reload();
        }
        redraw.or(self.reconcile_recovery_question())
    }

    /// Lets the keys go on while the change still runs.
    pub(super) fn release_tree_change(&mut self) -> Redraw {
        let mut text = None;
        if let Some(PendingFile::TreeChange {
            kind,
            name,
            wait,
            notice,
            ..
        }) = &mut self.file_pending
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
    pub(super) fn abandon_tree_change(&mut self) {
        let Some(slot) = self.reduction.mutation_slot.take() else {
            return;
        };
        match self.tree.pending_mutation() {
            Some(operation) => {
                self.reduction.events.commit(
                    slot,
                    EditorEvent::WorkspaceReconciliationRequired { operation },
                );
            }
            None => self.reduction.events.release(slot),
        }
    }

    /// Returns the change that runs, and the one that never started, for the
    /// report of the editor's end (D-024).
    ///
    /// The first value belongs before the waiting saves, and the second after
    /// them, so the report follows the order of the requests.
    pub(super) fn outstanding_changes(
        &self,
    ) -> (Option<UnconfirmedWrite>, Option<UnconfirmedWrite>) {
        let running = match &self.file_pending {
            Some(PendingFile::TreeChange {
                kind, path, notice, ..
            }) => Some(UnconfirmedWrite::change(
                path.clone(),
                kind.participle(),
                (!self.tree.holds_unsent_mutation()).then(|| notice.clone()),
            )),
            _ => None,
        };
        // A change that waits for a save, or for the answer of its question
        // about a taken destination, changed nothing.
        let asked = match &self.confirmation {
            Some(OpenQuestion::Confirm(confirmation)) => match &confirmation.action {
                ConfirmedAction::Overwrite { change, .. } => Some(change),
                _ => None,
            },
            _ => None,
        };
        let waiting = match &self.waiting.blocking {
            Some(BlockingFile::TreeChange { change, .. }) => Some(change),
            _ => asked,
        };
        let waiting = waiting.map(|change| {
            let (kind, entry) = ChangeKind::of(&change.operation);
            let path = self.root.as_path().join(entry);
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
}

#[cfg(test)]
#[path = "tree_change_tests.rs"]
mod tests;
