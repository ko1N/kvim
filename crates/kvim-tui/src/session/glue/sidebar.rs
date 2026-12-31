//! The `impl Session` part of the file-tree sidebar.
//!
//! The unit lives in `session/sidebar.rs`. This file holds the host entry
//! points of the sidebar, the delegates that other files call, the applier of
//! its effects, and the parts that read the buffers, the files, and the
//! recovery: the publication of a mutation and the workspace results.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use kvim_input::{Command, PromptKind};
use kvim_runtime::WatchBatch;
use kvim_workspace::{
    BufferId, BufferPathUpdate, DurableOutcome, FileBuffer, FileTree, GitStatusFailure,
    GitStatusRead, GitStatusRequest, MutationError, MutationOutcome, Overwrite, SaveIntent,
    TakenDestination, TransferMode, WorkspaceRequest, WorkspaceResult,
};

use crate::embed::{EditorEvent, InputRequest};
use crate::file_sidebar::{
    FileRow, FileSidebarClipboardOperation, FileSidebarClipboardOutcome, FileSidebarInput,
    FileSidebarOperation, FileSidebarOperationOutcome, FileSidebarOutcome,
};
use crate::language::{AfterSave, LanguageRequest};
use crate::session::Session;
use crate::session::close::UnsavedChanges;
use crate::session::confirm::{ConfirmationRequest, ConfirmedAction};
use crate::session::effect::Step;
use crate::session::messages::MessageLevel;
use crate::session::sidebar::{
    SidebarCx, TreeEffect, file_sidebar_hold_refusal, file_sidebar_paste_refusal,
    file_sidebar_queue_refusal, replaces_an_entry,
};
use crate::session::types::{FileRequestFailure, Redraw, focus_direction};
use crate::tree::overwrite_question;
use crate::window::WindowOutcome;

impl Session {
    /// Returns the workspace file tree that the sidebar shows.
    #[must_use]
    pub const fn file_tree(&self) -> &FileTree {
        self.sidebar.tree.tree()
    }

    /// Returns the file-sidebar rows that one embedded host draws.
    ///
    /// The call copies loaded state alone and reads no directory. See
    /// `docs/embedding.md`.
    pub(crate) fn file_rows(&self) -> Vec<FileRow> {
        self.sidebar.tree.host_rows()
    }

    /// Returns the worktree root as the header of the file sidebar shows it.
    pub(crate) fn file_root_label(&self) -> String {
        self.sidebar.tree.root_label()
    }

    /// Applies one file-sidebar input of an embedded host.
    ///
    /// The reduction latches the redraw request, exactly as one editor command
    /// does, so the host reads one `RedrawRequested` fact instead of a second
    /// return value. An expansion queues one directory read, which the next
    /// dispatch hands to the worker service.
    pub(crate) fn reduce_file_sidebar(&mut self, input: FileSidebarInput) -> FileSidebarOutcome {
        let outcome = self.sidebar.tree.reduce_host(input);
        self.reconcile_tree();
        self.note_redraw(Redraw::Needed);
        outcome
    }

    /// Applies one clipboard operation for a host-owned file sidebar.
    pub(crate) fn operate_file_sidebar_clipboard(
        &mut self,
        operation: FileSidebarClipboardOperation,
    ) -> FileSidebarClipboardOutcome {
        let outcome = match operation {
            FileSidebarClipboardOperation::Copy => self
                .sidebar
                .tree
                .hold(TransferMode::Copy)
                .map(|_| ())
                .map_err(file_sidebar_hold_refusal),
            FileSidebarClipboardOperation::Cut => self
                .sidebar
                .tree
                .hold(TransferMode::Move)
                .map(|_| ())
                .map_err(file_sidebar_hold_refusal),
            FileSidebarClipboardOperation::Paste => self
                .sidebar
                .tree
                .stage_paste()
                .map_err(file_sidebar_paste_refusal)
                .and_then(|change| {
                    self.request_tree_change(change, Overwrite::Refuse)
                        .map_err(file_sidebar_queue_refusal)
                }),
        };
        self.reconcile_tree();
        self.note_redraw(Redraw::Needed);
        match outcome {
            Ok(()) => FileSidebarClipboardOutcome::Applied,
            Err(refusal) => FileSidebarClipboardOutcome::Refused(refusal),
        }
    }

    /// Applies one private semantic operation for a host-owned file sidebar.
    pub(crate) fn operate_file_sidebar(
        &mut self,
        operation: FileSidebarOperation,
    ) -> FileSidebarOperationOutcome {
        let mut cx = SidebarCx {
            env: &self.env,
            windows: &self.windows,
            out: &mut self.out,
        };
        self.sidebar.operate_host(operation, &mut cx)
    }

    /// Reports whether the file-tree sidebar owns the keys.
    pub(in crate::session) fn sidebar_has_focus(&self) -> bool {
        self.sidebar.has_focus(&self.windows)
    }

    /// Opens the sidebar, expands the ancestors of the active file, and selects
    /// it.
    ///
    /// The sidebar then owns the keys, so the tree bindings act at once. A
    /// second `Ctrl-E` reaches the sidebar table, which closes the sidebar and
    /// returns the focus to the editor. See `docs/input-actions.md`.
    pub(in crate::session) fn reveal_active_file(&mut self) -> Redraw {
        let path = self.active_buffer().path().map(Path::to_path_buf);
        self.sidebar
            .reveal(path.as_deref(), &mut self.windows, &self.env, &mut self.out);
        self.sync_context();
        Redraw::Needed
    }

    /// Applies one semantic command while the sidebar holds the keys.
    ///
    /// The navigation commands are the buffer commands, so the tree moves by
    /// the same rule. The sidebar bounds every move by its own rows.
    pub(in crate::session) fn apply_tree_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
    ) -> Option<Redraw> {
        let mut cx = SidebarCx {
            env: &self.env,
            windows: &self.windows,
            out: &mut self.out,
        };
        let step = self.sidebar.command(command, count, &mut cx)?;
        Some(self.apply_tree_step(step))
    }

    /// Opens the selected file, or expands the selected directory.
    pub(in crate::session) fn open_selected_entry(&mut self) -> Redraw {
        let step = self.sidebar.open_selected(&self.windows);
        self.apply_tree_step(step)
    }

    /// Runs one accepted file-tree prompt line.
    pub(in crate::session) fn run_tree_prompt(
        &mut self,
        prompt: kvim_input::TreePrompt,
        text: &str,
    ) -> Redraw {
        let step = self.sidebar.prompt(prompt, text);
        self.apply_tree_step(step)
    }

    /// Applies the effects of one sidebar step, and returns the redraw that the
    /// step and its effects need.
    fn apply_tree_step(&mut self, step: Step<TreeEffect>) -> Redraw {
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            redraw = redraw.or(self.apply_tree_effect(effect));
        }
        redraw
    }

    /// Applies one effect of the sidebar at once.
    fn apply_tree_effect(&mut self, effect: TreeEffect) -> Redraw {
        match effect {
            TreeEffect::Open { path, window } => {
                // The sidebar holds the keys, but the file opens in the focused
                // editor window, so the record names that window and runs
                // before the open changes the buffer that it shows.
                self.record_jump();
                self.windows.focus_region(window);
                self.sync_context();
                match self.requested_path(&path) {
                    Ok(path) => self.open_now(path, None).or(Redraw::Needed),
                    Err(redraw) => redraw,
                }
            }
            TreeEffect::Prompt(prompt) => self.open_prompt(PromptKind::Tree(prompt)),
            TreeEffect::Ask { question, action } => self.ask_confirmation(question, action),
            TreeEffect::Mutate(staged) => self.start_tree_mutation(staged),
            TreeEffect::SaveActive => self.save_active(AfterSave::Stay, SaveIntent::Checked),
            TreeEffect::SelectMatch(direction) => self.select_tree_match(direction),
            TreeEffect::Window(command) => self.sidebar_window_command(command),
            TreeEffect::WatchReload => {
                self.start_watch_reload();
                Redraw::Skipped
            }
        }
    }

    /// Applies one window command that the focused sidebar answers.
    ///
    /// The focus keys leave the sidebar and the close key hides it. The resize
    /// keys move the inner border of the sidebar and keep the focus on it, so
    /// the user widens the file tree without leaving it first.
    fn sidebar_window_command(&mut self, command: Command) -> Redraw {
        if command == Command::CloseWindow {
            return self.close_window(UnsavedChanges::Protect);
        }
        match self.windows.apply(command) {
            WindowOutcome::Changed => {
                self.follow_focused_window();
                self.sync_context();
                Redraw::Needed
            }
            WindowOutcome::LastWindow => {
                debug_assert!(false, "every window close passes through close_window");
                Redraw::Skipped
            }
            WindowOutcome::Ignored | WindowOutcome::Unchanged => {
                if let Some(direction) = focus_direction(command) {
                    self.note_request(InputRequest::FocusBoundary(direction));
                }
                Redraw::Skipped
            }
        }
    }

    /// Takes the workspace request that the event loop must submit.
    ///
    /// The session never reads a directory and never changes a file itself, so
    /// the event loop hands the request to the bounded worker service. See
    /// `docs/responsiveness.md`.
    pub fn take_workspace_request(&mut self) -> Option<WorkspaceRequest> {
        self.sidebar.take_workspace_request()
    }

    /// Reports whether Git status is enabled for this session.
    ///
    /// This is an internal adapter seam for facades with explicit Git policy.
    #[doc(hidden)]
    #[must_use]
    pub fn git_status_enabled(&self) -> bool {
        self.sidebar.tree.git_status_enabled()
    }

    /// Reports whether a Git status request waits for dispatch.
    ///
    /// This is an internal adapter seam for facades with explicit Git policy.
    #[doc(hidden)]
    #[must_use]
    pub fn git_request_queued(&self) -> bool {
        self.sidebar.tree.git_request_queued()
    }

    /// Takes the Git status read that the bounded process service must run.
    ///
    /// The session never runs `git` itself, so the command leaves the session
    /// as a request and returns as one snapshot. See `docs/git.md`.
    pub fn take_git_request(&mut self) -> Option<GitStatusRequest> {
        self.sidebar.take_git_request()
    }

    /// Applies one completed Git status read as one state transition.
    ///
    /// A refused submission and a failed command both reach this entry point as
    /// a typed failure. The file tree keeps every row and every key, and it
    /// keeps the marks of the last successful read, so no failure removes
    /// workspace state. A missing `git` command reaches the message line once
    /// for each session.
    #[must_use]
    pub fn apply_git_result(&mut self, result: Result<GitStatusRead, GitStatusFailure>) -> Redraw {
        self.sidebar.apply_git(result, &mut self.out)
    }

    /// Applies one coalesced burst of workspace filesystem changes.
    ///
    /// The burst names the directories that changed, so the file tree reads
    /// only those and keeps its expansion, its selection, and its first visible
    /// row. The rows change when those reads return, so the burst itself paints
    /// nothing.
    ///
    /// The burst also starts one bounded check of every loaded buffer against
    /// its file, because a content change names no path and a removed file
    /// names only its directory. The buffers change when that check returns.
    /// See `docs/files.md`.
    ///
    /// The burst carries the part of the workspace that carries no watch, so
    /// this call also reports a registration that covers the workspace in part.
    #[must_use]
    pub fn apply_watch_batch(&mut self, batch: &WatchBatch) -> Redraw {
        let Some(step) = self.sidebar.apply_watch(batch, &self.env, &self.windows) else {
            return Redraw::Skipped;
        };
        let _ = self.apply_tree_step(step);
        self.sidebar
            .report_watch_coverage(batch.coverage(), &mut self.out)
    }

    /// Reports that no watcher observes the workspace, once for each session.
    ///
    /// The editor stays fully usable: the refresh command reads the workspace
    /// again by hand. See `docs/files.md`.
    #[must_use]
    pub fn report_watch_unavailable(&mut self) -> Redraw {
        self.sidebar.report_watch_unavailable(&mut self.out)
    }

    /// Applies one completed workspace operation as one state transition.
    #[must_use]
    pub fn apply_workspace_result(&mut self, result: WorkspaceResult) -> Redraw {
        let redraw = match result {
            WorkspaceResult::Directory { path, outcome } => {
                self.sidebar.tree.apply_directory(&path, outcome);
                Redraw::Needed
            }
            WorkspaceResult::Mutated { outcome } => {
                self.end_tree_change();
                let redraw = self.publish_mutation(outcome);
                self.after_tree_change().or(redraw)
            }
        };
        self.reconcile_tree();
        if self.files.reload_due {
            self.start_watch_reload();
        }
        redraw
    }

    /// Reports that one workspace operation produced no result.
    ///
    /// The workspace and the buffers keep the state that they held before the
    /// request, so the user can repeat the operation.
    #[must_use]
    pub fn abandon_workspace_request(&mut self, failure: FileRequestFailure) -> Redraw {
        if self.sidebar.tree.reads_directory() {
            self.sidebar.tree.abandon_request();
            self.set_message(failure.message(), MessageLevel::Error);
            return Redraw::Needed;
        }
        let slot = self.out.reduction.mutation_slot.take();
        self.release_slot(slot);
        self.sidebar.tree.abandon_request();
        self.end_tree_change();
        self.set_message(failure.message(), MessageLevel::Error);
        self.after_tree_change().or(Redraw::Needed)
    }

    /// Moves the visible tree rows so the selected row keeps the scroll margin.
    pub(in crate::session) fn reconcile_tree(&mut self) {
        self.sidebar.reconcile(&self.env, &self.windows);
    }

    /// Publishes one completed mutation as one visible state change.
    ///
    /// The buffer paths, the affected directories, and the new selection change
    /// together, so no window shows a path that the workspace no longer holds.
    fn publish_mutation(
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

    /// Moves the recovery records of renamed files that no buffer holds.
    fn move_unloaded_recovery(
        &mut self,
        moved: &[(PathBuf, PathBuf)],
        loaded: &[BufferPathUpdate],
    ) {
        for (from, to) in moved {
            if !loaded.iter().any(|update| update.path == *to) {
                self.queue_recovery_move(from.clone(), to.clone());
            }
        }
    }

    /// Asks the user before one mutation replaces the entries of its
    /// destinations, or reports the collision.
    ///
    /// The staging refused every taken destination, so the workspace still
    /// holds every entry here. Only a rename and a transfer offer an overwrite.
    /// A create keeps the plain refusal, because it writes one new entry.
    ///
    /// The refusal arrives from the worker, so another question can wait
    /// already. The editor then reports the collision and destroys nothing.
    fn report_collision(&mut self, entries: Vec<TakenDestination>) -> Redraw {
        let change = self.sidebar.tree.pending_change();
        self.sidebar.tree.abandon_request();
        let report = MutationError::Collision {
            entries: entries.clone(),
        }
        .to_string();
        let Some(change) = change.filter(|change| replaces_an_entry(&change.operation)) else {
            self.set_message(report, MessageLevel::Error);
            return Redraw::Needed;
        };
        let question = overwrite_question(&entries);
        let action = ConfirmedAction::Overwrite {
            change,
            destinations: entries,
        };
        if self.open_confirmation(question, action) == ConfirmationRequest::Refused {
            self.set_message(report, MessageLevel::Error);
        }
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "sidebar_tests.rs"]
mod tests;
