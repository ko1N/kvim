//! The file tree of the session: its keys, the commands of a host sidebar,
//! the workspace requests, the Git status, and the reports of the watcher.
//!
//! `tree_change.rs` holds the changes of the tree that wait for a file
//! operation. See `docs/files.md` and `docs/git.md`.

use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvim_editor::{MOTION_COUNT_MAX, SearchDirection, Viewport};
use kvim_input::{Command, PromptKind, TreePrompt};
use kvim_path::WorktreeRoot;
use kvim_runtime::{WatchBatch, WatchCoverage, watch_limit_setting};
use kvim_ui::{SidebarSide, WindowId};
use kvim_workspace::{
    BufferId, BufferPathUpdate, DurableOutcome, EntryKind, FileBuffer, FileOperation, FileTree,
    GitStatusFailure, GitStatusRead, GitStatusRequest, MutationError, MutationOutcome, Overwrite,
    SaveIntent, TakenDestination, TransferMode, WorkspaceRequest, WorkspaceResult,
};

use super::Session;
use super::close::UnsavedChanges;
use super::confirm::{ConfirmationRequest, ConfirmedAction};
use super::messages::MessageLevel;
use super::types::{FileRequestFailure, Redraw, focus_direction};
use crate::embed::{EditorEvent, InputRequest};
use crate::file_sidebar::{
    FileRow, FileSidebarClipboardOperation, FileSidebarClipboardOutcome,
    FileSidebarClipboardRefusal, FileSidebarInput, FileSidebarOperation,
    FileSidebarOperationOutcome, FileSidebarOutcome,
};
use crate::language::{AfterSave, LanguageRequest};
use crate::tree::{
    GitPublication, TREE_TITLE_ROWS, TreeMatchOutcome, TreeMotion, TreeRefusal, TreeSidebar,
    delete_question, overwrite_question,
};
use crate::window::WindowOutcome;

/// The file-tree sidebar of one session: the tree, its place in the window
/// tree, and the reports that the editor makes once.
#[derive(Debug)]
pub(super) struct SidebarState {
    /// The file-tree sidebar, its clipboard, and its workspace requests.
    pub(super) tree: TreeSidebar,
    /// The sidebar region of the window tree, while the tree ever opened it.
    pub(super) region: Option<WindowId>,
    /// The host-owned sidebar viewport, after the host records its geometry.
    ///
    /// The value stays separate from `region`, which remains the owner of
    /// standalone geometry. A host resize replaces this complete value.
    pub(super) host_viewport: Option<Viewport>,
    /// Reports whether the editor already named the missing `git` command.
    ///
    /// A missing command is a normal state, so the editor reports it once and
    /// stays usable without the repository state. See `docs/git.md`.
    pub(super) git_reported: bool,
    /// Reports whether the editor already named the state of the watcher.
    ///
    /// A host that refuses the watch is a normal state, so the editor reports
    /// it once and stays usable with the manual refresh. The missing watcher
    /// and the workspace that carries a watch in part share this flag, so one
    /// session shows one watch report and a later burst adds no noise. See
    /// `docs/files.md`.
    pub(super) watch_reported: bool,
}

impl SidebarState {
    /// Creates the state of a session whose tree never opened.
    pub(super) fn new(root: Arc<WorktreeRoot>) -> Self {
        Self {
            tree: TreeSidebar::new(root),
            region: None,
            host_viewport: None,
            git_reported: false,
            watch_reported: false,
        }
    }
}

/// Reports whether one operation can replace the entry of a destination.
///
/// A create writes one new entry, and a delete names no destination, so neither
/// offers an overwrite. See `docs/files.md`.
pub(super) fn replaces_an_entry(operation: &FileOperation) -> bool {
    matches!(
        operation,
        FileOperation::Rename { .. } | FileOperation::Transfer { .. }
    )
}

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
        let outcome = match operation {
            FileSidebarOperation::StartSearch(query) => {
                self.sidebar.tree.start_search(&query);
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::EndSearch => {
                self.sidebar.tree.end_search();
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::ReleaseHold => {
                self.sidebar.tree.release_hold();
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::NextMatch => {
                match self.sidebar.tree.select_match(SearchDirection::Forward) {
                    TreeMatchOutcome::Moved => FileSidebarOperationOutcome::Applied,
                    TreeMatchOutcome::Missed => FileSidebarOperationOutcome::SearchMissed,
                }
            }
            FileSidebarOperation::PreviousMatch => {
                match self.sidebar.tree.select_match(SearchDirection::Backward) {
                    TreeMatchOutcome::Moved => FileSidebarOperationOutcome::Applied,
                    TreeMatchOutcome::Missed => FileSidebarOperationOutcome::SearchMissed,
                }
            }
            FileSidebarOperation::RecordViewport {
                height_rows,
                width_cells,
            } => {
                self.sidebar.host_viewport = Some(Viewport::new(height_rows, width_cells));
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::HalfPageDown => {
                self.apply_owned_tree_command(Command::MoveHalfPageDown, None);
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::HalfPageUp => {
                self.apply_owned_tree_command(Command::MoveHalfPageUp, None);
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::FullPageDown => {
                self.apply_owned_tree_command(Command::MoveFullPageDown, None);
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::FullPageUp => {
                self.apply_owned_tree_command(Command::MoveFullPageUp, None);
                FileSidebarOperationOutcome::Applied
            }
        };
        self.reconcile_tree();
        self.note_redraw(Redraw::Needed);
        outcome
    }

    /// Reports whether the file-tree sidebar owns the keys.
    pub(super) fn sidebar_has_focus(&self) -> bool {
        self.sidebar
            .region
            .is_some_and(|id| self.windows.focused_region() == id)
    }

    /// Shows the file-tree sidebar and returns its region.
    ///
    /// The sidebar keeps one identity for the complete session, so hiding and
    /// showing it never builds a second region. Returns `None` when the window
    /// tree cannot issue a region identity.
    fn show_sidebar(&mut self) -> Option<WindowId> {
        if !self.env.presentation.file_sidebar_embedded() {
            return None;
        }
        match self.sidebar.region {
            Some(id) => {
                self.windows.set_sidebar_visible(SidebarSide::Right, true);
                Some(id)
            }
            None => {
                let id = self.windows.open_sidebar(
                    SidebarSide::Right,
                    self.env.settings.windows.file_tree_width_cells,
                )?;
                self.sidebar.region = Some(id);
                Some(id)
            }
        }
    }

    /// Opens the sidebar, expands the ancestors of the active file, and selects
    /// it.
    ///
    /// The sidebar then owns the keys, so the tree bindings act at once. A
    /// second `Ctrl-E` reaches the sidebar table, which closes the sidebar and
    /// returns the focus to the editor. See `docs/input-actions.md`.
    pub(super) fn reveal_active_file(&mut self) -> Redraw {
        let path = self.active_buffer().path().map(Path::to_path_buf);
        let region = self.show_sidebar();
        match path {
            Some(path) => self.sidebar.tree.reveal(&path),
            None => self.set_message(NO_REVEAL_PATH_NOTE, MessageLevel::Info),
        }
        if let Some(region) = region {
            self.windows.focus_region(region);
        }
        self.sync_context();
        Redraw::Needed
    }

    /// Applies one semantic command while the sidebar holds the keys.
    ///
    /// The navigation commands are the buffer commands, so the tree moves by
    /// the same rule. The sidebar bounds every move by its own rows.
    pub(super) fn apply_tree_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
    ) -> Option<Redraw> {
        if !tree_owns(command) {
            return None;
        }
        Some(self.apply_owned_tree_command(command, count))
    }

    /// Applies one command that the sidebar owns.
    fn apply_owned_tree_command(&mut self, command: Command, count: Option<NonZeroU32>) -> Redraw {
        let repeat = count
            .map_or(1, |value| value.get() as usize)
            .min(MOTION_COUNT_MAX);
        match command {
            Command::MoveDown => self.sidebar.tree.move_selection(TreeMotion::Down(repeat)),
            Command::MoveUp => self.sidebar.tree.move_selection(TreeMotion::Up(repeat)),
            Command::MoveHalfPageDown => {
                let rows = self.tree_viewport().map_or(1, Viewport::half_page_rows);
                self.sidebar
                    .tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveHalfPageUp => {
                let rows = self.tree_viewport().map_or(1, Viewport::half_page_rows);
                self.sidebar
                    .tree
                    .move_selection(TreeMotion::Up(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageDown => {
                let rows = self.tree_viewport().map_or(1, Viewport::full_page_rows);
                self.sidebar
                    .tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageUp => {
                let rows = self.tree_viewport().map_or(1, Viewport::full_page_rows);
                self.sidebar
                    .tree
                    .move_selection(TreeMotion::Up(rows.saturating_mul(repeat)));
            }
            // A count before `gg` or `G` names one row, not a number of steps,
            // exactly as it names one line in a buffer window.
            Command::MoveFirstLine => {
                let row = count.map_or(0, |value| value.get() as usize - 1);
                self.sidebar.tree.move_selection(TreeMotion::ToRow(row));
            }
            Command::MoveLastLine => {
                let motion = count.map_or(TreeMotion::LastRow, |value| {
                    TreeMotion::ToRow(value.get() as usize - 1)
                });
                self.sidebar.tree.move_selection(motion);
            }
            Command::SearchNext => return self.select_tree_match(SearchDirection::Forward),
            Command::SearchPrevious => return self.select_tree_match(SearchDirection::Backward),
            // `Esc` and `Ctrl-C` cancel the sidebar work of the user, so
            // they end the search and release the held entry together.
            Command::EndSearch => {
                self.sidebar.tree.end_search();
                self.sidebar.tree.release_hold();
            }
            Command::TreeSelectParent => self.sidebar.tree.select_parent(),
            Command::TreeToggleEntry => self.sidebar.tree.toggle_selected(),
            Command::TreeCollapseEntry => self.sidebar.tree.collapse_selected(),
            Command::TreeExpandEntry => return self.expand_selected_entry(),
            Command::TreeRefresh => self.sidebar.tree.refresh_all(),
            Command::TreeToggleHidden => self.sidebar.tree.toggle_hidden(),
            Command::TreeOpenEntry => return self.open_selected_entry(),
            Command::TreeSearch => return self.open_prompt(PromptKind::Tree(TreePrompt::Search)),
            Command::TreeAddFile => {
                return self.open_prompt(PromptKind::Tree(TreePrompt::AddFile));
            }
            Command::TreeAddDirectory => {
                return self.open_prompt(PromptKind::Tree(TreePrompt::AddDirectory));
            }
            Command::TreeRename => return self.open_prompt(PromptKind::Tree(TreePrompt::Rename)),
            Command::TreeCopyEntry => return self.hold_entry(TransferMode::Copy),
            Command::TreeCutEntry => return self.hold_entry(TransferMode::Move),
            Command::TreeDelete => return self.confirm_tree_delete(),
            Command::TreePasteEntries => {
                let staged = self.sidebar.tree.stage_paste();
                return self.start_tree_mutation(staged);
            }
            Command::SaveBuffer => {
                return self.save_active(AfterSave::Stay, SaveIntent::Checked);
            }
            Command::CloseWindow
            | Command::FocusWindowLeft
            | Command::FocusWindowDown
            | Command::FocusWindowUp
            | Command::FocusWindowRight
            | Command::ResizeWindowLeft
            | Command::ResizeWindowDown
            | Command::ResizeWindowUp
            | Command::ResizeWindowRight => return self.sidebar_window_command(command),
            // The sidebar table holds no other command.
            _ => return Redraw::Skipped,
        }
        Redraw::Needed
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

    /// Opens the selected file, or expands the selected directory.
    ///
    /// A file opens in the editor window that held the focus before the
    /// sidebar, and the focus follows it, so the user types in the new buffer.
    pub(super) fn open_selected_entry(&mut self) -> Redraw {
        let selected = self.sidebar.tree.open_selected();
        self.open_tree_selection(selected)
    }

    /// Expands the selected directory, or opens the selected file.
    ///
    /// `l` reaches this entry point. An already expanded directory stays open.
    /// See `docs/input-actions.md`.
    fn expand_selected_entry(&mut self) -> Redraw {
        let selected = self.sidebar.tree.expand_selected();
        self.open_tree_selection(selected)
    }

    /// Opens one file that the sidebar selected, and moves the focus to it.
    fn open_tree_selection(&mut self, selected: Option<PathBuf>) -> Redraw {
        let Some(path) = selected else {
            return Redraw::Needed;
        };
        // The sidebar holds the keys, but the file opens in the focused editor
        // window, so the record names that window and runs before the open
        // changes the buffer that it shows.
        self.record_jump();
        let window = self.windows.focused_window();
        self.windows.focus_region(window);
        self.sync_context();
        match self.requested_path(&path) {
            Ok(path) => self.open_now(path, None).or(Redraw::Needed),
            Err(redraw) => redraw,
        }
    }

    /// Holds the selected entry in the file-operation clipboard.
    fn hold_entry(&mut self, mode: TransferMode) -> Redraw {
        match self.sidebar.tree.hold(mode) {
            Ok(path) => {
                let verb = match mode {
                    TransferMode::Copy => "copied",
                    TransferMode::Move => "cut",
                };
                self.set_message(
                    format!("{} is {verb} for the next paste", path.display()),
                    MessageLevel::Info,
                );
            }
            Err(refusal) => self.set_message(refusal.message(), MessageLevel::Warning),
        }
        Redraw::Needed
    }

    /// Asks the user before the editor removes the selected entries.
    ///
    /// The tree reads its selection first, so a refusal reaches the user with
    /// no question. Only a delete that would proceed asks. The answer stages
    /// the removal, so the entries reach the worker at answer time. See
    /// `docs/files.md`.
    fn confirm_tree_delete(&mut self) -> Redraw {
        let entries = match self.sidebar.tree.delete_selection() {
            Ok(entries) => entries,
            Err(refusal) => {
                self.set_message(refusal.message(), MessageLevel::Warning);
                return Redraw::Needed;
            }
        };
        debug_assert!(
            !entries.is_empty(),
            "a selection that names no entry refuses instead"
        );
        let paths: Vec<PathBuf> = entries
            .iter()
            .map(|entry| entry.path.as_path().to_path_buf())
            .collect();
        let question = delete_question(&paths);
        self.ask_confirmation(question, ConfirmedAction::DeleteEntries { entries })
    }

    /// Runs one accepted file-tree prompt line.
    pub(super) fn run_tree_prompt(&mut self, prompt: TreePrompt, text: &str) -> Redraw {
        match prompt {
            TreePrompt::Search => {
                self.sidebar.tree.start_search(text);
                Redraw::Needed
            }
            TreePrompt::AddFile => {
                let staged = self.sidebar.tree.stage_create(text, EntryKind::File);
                self.start_tree_mutation(staged)
            }
            TreePrompt::AddDirectory => {
                let staged = self.sidebar.tree.stage_create(text, EntryKind::Directory);
                self.start_tree_mutation(staged)
            }
            TreePrompt::Rename => {
                let staged = self.sidebar.tree.stage_rename(text);
                self.start_tree_mutation(staged)
            }
        }
    }

    /// Takes the workspace request that the event loop must submit.
    ///
    /// The session never reads a directory and never changes a file itself, so
    /// the event loop hands the request to the bounded worker service. See
    /// `docs/responsiveness.md`.
    pub fn take_workspace_request(&mut self) -> Option<WorkspaceRequest> {
        self.sidebar.tree.take_request()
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
        self.sidebar.tree.take_git_request()
    }

    /// Applies one completed Git status read as one state transition.
    ///
    /// A refused submission and a failed command both reach this entry point as
    /// a typed failure. The file tree keeps every row and every key, and it
    /// keeps the marks of the last successful read, so no failure removes
    /// workspace state. A missing `git` command reaches the message line once
    /// for each session.
    ///
    /// One status read takes more than one command, so a step that needs a
    /// further command returns to the outbox instead of publishing.
    #[must_use]
    pub fn apply_git_result(&mut self, result: Result<GitStatusRead, GitStatusFailure>) -> Redraw {
        let after_failure = self.sidebar.tree.take_git_after_failure();
        // A passed bound of one submodule read leaves only that submodule
        // unchecked, and the read continues.
        let result = match (result, after_failure) {
            (Err(GitStatusFailure::Unavailable(_)), Some(read)) => Ok(read),
            (result, _) => result,
        };
        let failure = match result {
            Ok(GitStatusRead::Pending(request)) => {
                self.sidebar.tree.resume_git_status(request);
                return Redraw::Skipped;
            }
            Ok(GitStatusRead::Published(snapshot)) => {
                match self.sidebar.tree.apply_git_status(snapshot) {
                    GitPublication::Applied => return Redraw::Needed,
                    GitPublication::Obsolete => return Redraw::Skipped,
                }
            }
            Err(failure) => failure,
        };
        if failure == GitStatusFailure::CommandMissing && !self.sidebar.git_reported {
            self.sidebar.git_reported = true;
            self.set_message(GIT_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        Redraw::Skipped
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
        if batch
            .root()
            .is_some_and(|root| root != self.env.root.as_ref())
        {
            return Redraw::Skipped;
        }
        self.sidebar.tree.apply_watch(batch);
        self.reconcile_tree();
        self.start_watch_reload();
        self.report_watch_coverage(batch.coverage())
    }

    /// Reports that no watcher observes the workspace, once for each session.
    ///
    /// The editor stays fully usable: the refresh command reads the workspace
    /// again by hand. See `docs/files.md`.
    #[must_use]
    pub fn report_watch_unavailable(&mut self) -> Redraw {
        if self.sidebar.watch_reported {
            return Redraw::Skipped;
        }
        self.sidebar.watch_reported = true;
        self.set_message(WATCH_MISSING_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports a workspace that carries a watch in part, once for each session.
    ///
    /// A registration that covers the whole workspace reports nothing. Every
    /// other registration names its cause, because the watch limit of the host
    /// and the directory that no watch can name need two different actions. The editor stays
    /// fully usable in both cases, and the refresh command reads the workspace
    /// again by hand.
    ///
    /// The report shares the flag of the missing watcher, so one session shows
    /// one watch report and every later burst stays quiet. See
    /// `docs/files.md`.
    #[must_use]
    fn report_watch_coverage(&mut self, coverage: WatchCoverage) -> Redraw {
        if coverage.is_complete() || self.sidebar.watch_reported {
            return Redraw::Skipped;
        }
        self.sidebar.watch_reported = true;
        self.set_message(
            watch_coverage_note(coverage, watch_limit_setting()),
            MessageLevel::Warning,
        );
        Redraw::Needed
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

    /// Returns the visible region of the file-tree sidebar.
    ///
    /// The layout owns the rectangle of the sidebar, and the title row sits
    /// above the entries, so the region of the rows is one row shorter. The
    /// page moves read the half-page and the full-page rule from this value, so
    /// `Ctrl-D` covers the same fraction of the sidebar as it covers of a
    /// buffer window.
    ///
    /// A hidden sidebar, and a sidebar that holds the title alone, report no
    /// region.
    fn tree_viewport(&self) -> Option<Viewport> {
        if !self.env.presentation.file_sidebar_embedded() {
            return self.sidebar.host_viewport;
        }
        let area = self
            .sidebar
            .region
            .and_then(|id| self.windows.layout().area(id))?;
        let rows = NonZeroU16::new(area.height.saturating_sub(TREE_TITLE_ROWS))?;
        let cells = NonZeroU16::new(area.width)?;
        Some(Viewport::new(rows, cells))
    }

    /// Moves the visible tree rows so the selected row keeps the scroll margin.
    ///
    /// The sidebar reads the same margin as a buffer window, so both regions
    /// keep the same number of rows around the reader.
    pub(super) fn reconcile_tree(&mut self) {
        let viewport = self.tree_viewport();
        self.sidebar.tree.reconcile(
            viewport,
            usize::from(self.env.settings.display.scrolloff_rows),
        );
    }
}

/// The message that a reveal of a buffer without a file name shows.
pub(super) const NO_REVEAL_PATH_NOTE: &str =
    "the buffer holds no file name; the file tree shows the workspace";

/// Reports whether the sidebar owns one command.
///
/// The sidebar table binds these commands, so a key that reaches one of them
/// while the sidebar holds the focus acts on the tree. Every other command
/// falls through to the owner that the session picks next, which is how a
/// leader sequence reaches its command from the sidebar. See
/// `docs/input-actions.md`.
pub(super) const fn tree_owns(command: Command) -> bool {
    matches!(
        command,
        Command::CloseWindow
            | Command::EndSearch
            | Command::FocusWindowDown
            | Command::FocusWindowLeft
            | Command::FocusWindowRight
            | Command::FocusWindowUp
            | Command::MoveDown
            | Command::MoveFirstLine
            | Command::MoveFullPageDown
            | Command::MoveFullPageUp
            | Command::MoveHalfPageDown
            | Command::MoveHalfPageUp
            | Command::MoveLastLine
            | Command::MoveUp
            | Command::ResizeWindowDown
            | Command::ResizeWindowLeft
            | Command::ResizeWindowRight
            | Command::ResizeWindowUp
            | Command::SaveBuffer
            | Command::SearchNext
            | Command::SearchPrevious
            | Command::TreeAddDirectory
            | Command::TreeAddFile
            | Command::TreeCollapseEntry
            | Command::TreeCopyEntry
            | Command::TreeCutEntry
            | Command::TreeDelete
            | Command::TreeExpandEntry
            | Command::TreeOpenEntry
            | Command::TreePasteEntries
            | Command::TreeRefresh
            | Command::TreeRename
            | Command::TreeSearch
            | Command::TreeSelectParent
            | Command::TreeToggleEntry
            | Command::TreeToggleHidden
    )
}

pub(super) const GIT_MISSING_NOTE: &str =
    "the `git` command is not available; the file tree shows no repository state";

/// The message that a refused workspace watch shows once for each session.
pub(super) const WATCH_MISSING_NOTE: &str =
    "the workspace watcher could not start; the file tree updates on a refresh";

/// The action that a workspace without a complete watch always offers.
pub(super) const WATCH_REFRESH_ACTION: &str = "the file tree updates on a refresh";

/// Returns the report of a workspace that carries a watch in part.
///
/// The note names the cause first, because the message line shows the start of
/// a long report. The host refuses a watch at a limit that `setting` names, and
/// the user raises that limit. A directory whose path no watch can name needs
/// no setting, because the refresh command reads the workspace by hand.
///
/// A platform that publishes no name of its watch limit still reports the
/// refusal and its cause. See `docs/files.md`.
pub(crate) fn watch_coverage_note(coverage: WatchCoverage, setting: Option<&str>) -> String {
    debug_assert!(
        !coverage.is_complete(),
        "a complete registration reports nothing"
    );
    let mut causes: Vec<String> = Vec::new();
    if coverage.refused > 0 {
        let refused = coverage.refused;
        causes.push(format!("the host refused {refused} workspace watches"));
    }
    if coverage.truncated {
        causes.push("a workspace directory has a path that no watch can name".to_owned());
    }
    let action = match (coverage.at_limit, setting) {
        (true, Some(setting)) => format!("raise `{setting}`"),
        (true, None) => "raise the watch limit of the host".to_owned(),
        (false, _) => WATCH_REFRESH_ACTION.to_owned(),
    };
    format!("{}; {action}", causes.join(" and "))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TreeMutationQueueRefusal {
    ViewOnly,
    Tree(TreeRefusal),
}

pub(super) fn file_sidebar_hold_refusal(refusal: TreeRefusal) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeRefusal::NoSelection => FileSidebarClipboardRefusal::NoSelection,
        TreeRefusal::EntryGone => FileSidebarClipboardRefusal::EntryGone,
        TreeRefusal::EmptyName
        | TreeRefusal::NameHasPath
        | TreeRefusal::EmptyComponent
        | TreeRefusal::NameTooLong
        | TreeRefusal::PathTooLong
        | TreeRefusal::ClipboardEmpty
        | TreeRefusal::OutsideWorkspace
        | TreeRefusal::Busy => unreachable!("holding a selected entry cannot produce {refusal:?}"),
    }
}

pub(super) fn file_sidebar_paste_refusal(refusal: TreeRefusal) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeRefusal::ClipboardEmpty => FileSidebarClipboardRefusal::ClipboardEmpty,
        TreeRefusal::EntryGone => FileSidebarClipboardRefusal::EntryGone,
        TreeRefusal::OutsideWorkspace => FileSidebarClipboardRefusal::OutsideWorkspace,
        TreeRefusal::NoSelection
        | TreeRefusal::EmptyName
        | TreeRefusal::NameHasPath
        | TreeRefusal::EmptyComponent
        | TreeRefusal::NameTooLong
        | TreeRefusal::PathTooLong
        | TreeRefusal::Busy => unreachable!("staging a paste cannot produce {refusal:?}"),
    }
}

pub(super) fn file_sidebar_queue_refusal(
    refusal: TreeMutationQueueRefusal,
) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeMutationQueueRefusal::ViewOnly => FileSidebarClipboardRefusal::ViewOnly,
        TreeMutationQueueRefusal::Tree(TreeRefusal::Busy) => FileSidebarClipboardRefusal::Busy,
        TreeMutationQueueRefusal::Tree(refusal) => {
            unreachable!("queuing a staged paste cannot produce {refusal:?}")
        }
    }
}

#[cfg(test)]
#[path = "sidebar_tests.rs"]
mod tests;
