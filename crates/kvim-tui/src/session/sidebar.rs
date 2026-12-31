//! The file tree of the session: its keys, the commands of a host sidebar,
//! the workspace requests, the Git status, and the reports of the watcher.
//!
//! The unit owns the tree, its place in the window tree, and the reports that
//! the editor makes once. A command that needs another part of the editor
//! returns one [`TreeEffect`] to the coordinator (D-039).
//!
//! `tree_change.rs` holds the changes of the tree that wait for a file
//! operation. See `docs/files.md` and `docs/git.md`.

use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvim_editor::{MOTION_COUNT_MAX, SearchDirection, Viewport};
use kvim_input::{Command, TreePrompt};
use kvim_path::WorktreeRoot;
use kvim_runtime::{WatchBatch, WatchCoverage, watch_limit_setting};
use kvim_ui::{SidebarSide, WindowId};
use kvim_workspace::{
    EntryKind, FileOperation, GitStatus, GitStatusFailure, GitStatusRead, GitStatusRequest,
    TransferMode, WorkspaceRequest,
};

use super::confirm::ConfirmedAction;
use super::effect::Step;
use super::env::Env;
use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::Redraw;
use crate::file_sidebar::{
    FileSidebarClipboardRefusal, FileSidebarOperation, FileSidebarOperationOutcome,
};
use crate::tree::{
    GitPublication, TREE_TITLE_ROWS, TreeChange, TreeMatchOutcome, TreeMotion, TreeRefusal,
    TreeSidebar, delete_question,
};
use crate::window::Windows;

/// What the sidebar reads and reports through while it runs one command.
///
/// The facts of the host and the window tree are read-only. The sinks take the
/// message and the redraw request.
pub(super) struct SidebarCx<'a> {
    /// What the host gave the editor.
    pub(super) env: &'a Env,
    /// The window tree, for the focus and the geometry of the sidebar.
    pub(super) windows: &'a Windows,
    /// The message line and the reduction of the running input.
    pub(super) out: &'a mut Sinks,
}

/// What the sidebar needs another part of the editor to do.
///
/// The coordinator applies each effect at once, in the order that the unit
/// returned it (D-039).
#[derive(Debug)]
#[must_use]
pub(super) enum TreeEffect {
    /// Open one file that the tree selected in the window that held the focus
    /// before the sidebar, and move the focus to it.
    Open {
        /// The file that the tree selected.
        path: PathBuf,
        /// The editor window that receives the file.
        window: WindowId,
    },
    /// Open the prompt line of one tree command.
    Prompt(TreePrompt),
    /// Ask the user before an action that destroys entries.
    Ask {
        /// The text of the question.
        question: String,
        /// What the answer performs.
        action: ConfirmedAction,
    },
    /// Request one staged change of the tree, or report its refusal.
    Mutate(Result<TreeChange, TreeRefusal>),
    /// Save the active buffer, as the save key of the tree does.
    SaveActive,
    /// Move the selection to the next or the previous match of the search.
    SelectMatch(SearchDirection),
    /// Apply one window command that the focused sidebar answers.
    Window(Command),
    /// Check every loaded buffer against its file after a workspace change.
    WatchReload,
}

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
    /// The files that the newest applied Git status names as changed, in path
    /// order, with their state. The change list reads them.
    pub(super) committed: Vec<(PathBuf, GitStatus)>,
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
            committed: Vec::new(),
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

impl SidebarState {
    /// Reports whether the file-tree sidebar owns the keys.
    pub(super) fn has_focus(&self, windows: &Windows) -> bool {
        self.region.is_some_and(|id| windows.focused_region() == id)
    }

    /// Shows the file-tree sidebar and returns its region.
    ///
    /// The sidebar keeps one identity for the complete session, so hiding and
    /// showing it never builds a second region. Returns `None` when the window
    /// tree cannot issue a region identity.
    pub(super) fn show(&mut self, windows: &mut Windows, env: &Env) -> Option<WindowId> {
        if !env.presentation.file_sidebar_embedded() {
            return None;
        }
        match self.region {
            Some(id) => {
                windows.set_sidebar_visible(SidebarSide::Right, true);
                Some(id)
            }
            None => {
                let id = windows.open_sidebar(
                    SidebarSide::Right,
                    env.settings.windows.file_tree_width_cells,
                )?;
                self.region = Some(id);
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
    pub(super) fn reveal(
        &mut self,
        path: Option<&Path>,
        windows: &mut Windows,
        env: &Env,
        out: &mut Sinks,
    ) {
        let region = self.show(windows, env);
        match path {
            Some(path) => self.tree.reveal(path),
            None => out.message(NO_REVEAL_PATH_NOTE, MessageLevel::Info),
        }
        if let Some(region) = region {
            windows.focus_region(region);
        }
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
    fn viewport(&self, env: &Env, windows: &Windows) -> Option<Viewport> {
        if !env.presentation.file_sidebar_embedded() {
            return self.host_viewport;
        }
        let area = self.region.and_then(|id| windows.layout().area(id))?;
        let rows = NonZeroU16::new(area.height.saturating_sub(TREE_TITLE_ROWS))?;
        let cells = NonZeroU16::new(area.width)?;
        Some(Viewport::new(rows, cells))
    }

    /// Moves the visible tree rows so the selected row keeps the scroll margin.
    ///
    /// The sidebar reads the same margin as a buffer window, so both regions
    /// keep the same number of rows around the reader.
    pub(super) fn reconcile(&mut self, env: &Env, windows: &Windows) {
        let viewport = self.viewport(env, windows);
        self.tree
            .reconcile(viewport, usize::from(env.settings.display.scrolloff_rows));
    }

    /// Applies one semantic command while the sidebar holds the keys.
    ///
    /// The navigation commands are the buffer commands, so the tree moves by
    /// the same rule. The sidebar bounds every move by its own rows. Returns
    /// `None` for a command that the sidebar does not own.
    pub(super) fn command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        cx: &mut SidebarCx<'_>,
    ) -> Option<Step<TreeEffect>> {
        if !tree_owns(command) {
            return None;
        }
        Some(self.apply_owned(command, count, cx))
    }

    /// Applies one command that the sidebar owns.
    fn apply_owned(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        cx: &mut SidebarCx<'_>,
    ) -> Step<TreeEffect> {
        let repeat = count
            .map_or(1, |value| value.get() as usize)
            .min(MOTION_COUNT_MAX);
        let viewport = self.viewport(cx.env, cx.windows);
        match command {
            Command::MoveDown => self.tree.move_selection(TreeMotion::Down(repeat)),
            Command::MoveUp => self.tree.move_selection(TreeMotion::Up(repeat)),
            Command::MoveHalfPageDown => {
                let rows = viewport.map_or(1, Viewport::half_page_rows);
                self.tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveHalfPageUp => {
                let rows = viewport.map_or(1, Viewport::half_page_rows);
                self.tree
                    .move_selection(TreeMotion::Up(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageDown => {
                let rows = viewport.map_or(1, Viewport::full_page_rows);
                self.tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageUp => {
                let rows = viewport.map_or(1, Viewport::full_page_rows);
                self.tree
                    .move_selection(TreeMotion::Up(rows.saturating_mul(repeat)));
            }
            // A count before `gg` or `G` names one row, not a number of steps,
            // exactly as it names one line in a buffer window.
            Command::MoveFirstLine => {
                let row = count.map_or(0, |value| value.get() as usize - 1);
                self.tree.move_selection(TreeMotion::ToRow(row));
            }
            Command::MoveLastLine => {
                let motion = count.map_or(TreeMotion::LastRow, |value| {
                    TreeMotion::ToRow(value.get() as usize - 1)
                });
                self.tree.move_selection(motion);
            }
            Command::SearchNext => {
                return effect(TreeEffect::SelectMatch(SearchDirection::Forward));
            }
            Command::SearchPrevious => {
                return effect(TreeEffect::SelectMatch(SearchDirection::Backward));
            }
            // `Esc` and `Ctrl-C` cancel the sidebar work of the user, so
            // they end the search and release the held entry together.
            Command::EndSearch => {
                self.tree.end_search();
                self.tree.release_hold();
            }
            Command::TreeSelectParent => self.tree.select_parent(),
            Command::TreeToggleEntry => self.tree.toggle_selected(),
            Command::TreeCollapseEntry => self.tree.collapse_selected(),
            Command::TreeExpandEntry => return self.expand_selected(cx.windows),
            Command::TreeRefresh => self.tree.refresh_all(),
            Command::TreeToggleHidden => self.tree.toggle_hidden(),
            Command::TreeOpenEntry => return self.open_selected(cx.windows),
            Command::TreeSearch => return effect(TreeEffect::Prompt(TreePrompt::Search)),
            Command::TreeAddFile => return effect(TreeEffect::Prompt(TreePrompt::AddFile)),
            Command::TreeAddDirectory => {
                return effect(TreeEffect::Prompt(TreePrompt::AddDirectory));
            }
            Command::TreeRename => return effect(TreeEffect::Prompt(TreePrompt::Rename)),
            Command::TreeCopyEntry => {
                return Step::done(self.hold_entry(TransferMode::Copy, cx.out));
            }
            Command::TreeCutEntry => {
                return Step::done(self.hold_entry(TransferMode::Move, cx.out));
            }
            Command::TreeDelete => return self.confirm_delete(cx.out),
            Command::TreePasteEntries => {
                return effect(TreeEffect::Mutate(self.tree.stage_paste()));
            }
            Command::SaveBuffer => return effect(TreeEffect::SaveActive),
            Command::CloseWindow
            | Command::FocusWindowLeft
            | Command::FocusWindowDown
            | Command::FocusWindowUp
            | Command::FocusWindowRight
            | Command::ResizeWindowLeft
            | Command::ResizeWindowDown
            | Command::ResizeWindowUp
            | Command::ResizeWindowRight => return effect(TreeEffect::Window(command)),
            // The sidebar table holds no other command.
            _ => return Step::done(Redraw::Skipped),
        }
        Step::done(Redraw::Needed)
    }

    /// Opens the selected file, or expands the selected directory.
    ///
    /// A file opens in the editor window that held the focus before the
    /// sidebar, and the focus follows it, so the user types in the new buffer.
    pub(super) fn open_selected(&mut self, windows: &Windows) -> Step<TreeEffect> {
        let selected = self.tree.open_selected();
        Self::open_selection(selected, windows)
    }

    /// Expands the selected directory, or opens the selected file.
    ///
    /// `l` reaches this entry point. An already expanded directory stays open.
    /// See `docs/input-actions.md`.
    fn expand_selected(&mut self, windows: &Windows) -> Step<TreeEffect> {
        let selected = self.tree.expand_selected();
        Self::open_selection(selected, windows)
    }

    /// Names the file that the sidebar selected, and the window that gets it.
    fn open_selection(selected: Option<PathBuf>, windows: &Windows) -> Step<TreeEffect> {
        let Some(path) = selected else {
            return Step::done(Redraw::Needed);
        };
        effect(TreeEffect::Open {
            path,
            window: windows.focused_window(),
        })
    }

    /// Holds the selected entry in the file-operation clipboard.
    fn hold_entry(&mut self, mode: TransferMode, out: &mut Sinks) -> Redraw {
        match self.tree.hold(mode) {
            Ok(path) => {
                let verb = match mode {
                    TransferMode::Copy => "copied",
                    TransferMode::Move => "cut",
                };
                out.message(
                    format!("{} is {verb} for the next paste", path.display()),
                    MessageLevel::Info,
                );
            }
            Err(refusal) => out.message(refusal.message(), MessageLevel::Warning),
        }
        Redraw::Needed
    }

    /// Asks the user before the editor removes the selected entries.
    ///
    /// The tree reads its selection first, so a refusal reaches the user with
    /// no question. Only a delete that would proceed asks. The answer stages
    /// the removal, so the entries reach the worker at answer time. See
    /// `docs/files.md`.
    fn confirm_delete(&mut self, out: &mut Sinks) -> Step<TreeEffect> {
        let entries = match self.tree.delete_selection() {
            Ok(entries) => entries,
            Err(refusal) => {
                out.message(refusal.message(), MessageLevel::Warning);
                return Step::done(Redraw::Needed);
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
        effect(TreeEffect::Ask {
            question: delete_question(&paths),
            action: ConfirmedAction::DeleteEntries { entries },
        })
    }

    /// Runs one accepted file-tree prompt line.
    pub(super) fn prompt(&mut self, prompt: TreePrompt, text: &str) -> Step<TreeEffect> {
        match prompt {
            TreePrompt::Search => {
                self.tree.start_search(text);
                Step::done(Redraw::Needed)
            }
            TreePrompt::AddFile => effect(TreeEffect::Mutate(
                self.tree.stage_create(text, EntryKind::File),
            )),
            TreePrompt::AddDirectory => effect(TreeEffect::Mutate(
                self.tree.stage_create(text, EntryKind::Directory),
            )),
            TreePrompt::Rename => effect(TreeEffect::Mutate(self.tree.stage_rename(text))),
        }
    }

    /// Applies one private semantic operation for a host-owned file sidebar.
    pub(super) fn operate_host(
        &mut self,
        operation: FileSidebarOperation,
        cx: &mut SidebarCx<'_>,
    ) -> FileSidebarOperationOutcome {
        let outcome = match operation {
            FileSidebarOperation::StartSearch(query) => {
                self.tree.start_search(&query);
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::EndSearch => {
                self.tree.end_search();
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::ReleaseHold => {
                self.tree.release_hold();
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::NextMatch => {
                match self.tree.select_match(SearchDirection::Forward) {
                    TreeMatchOutcome::Moved => FileSidebarOperationOutcome::Applied,
                    TreeMatchOutcome::Missed => FileSidebarOperationOutcome::SearchMissed,
                }
            }
            FileSidebarOperation::PreviousMatch => {
                match self.tree.select_match(SearchDirection::Backward) {
                    TreeMatchOutcome::Moved => FileSidebarOperationOutcome::Applied,
                    TreeMatchOutcome::Missed => FileSidebarOperationOutcome::SearchMissed,
                }
            }
            FileSidebarOperation::RecordViewport {
                height_rows,
                width_cells,
            } => {
                self.host_viewport = Some(Viewport::new(height_rows, width_cells));
                FileSidebarOperationOutcome::Applied
            }
            FileSidebarOperation::HalfPageDown => self.page(Command::MoveHalfPageDown, cx),
            FileSidebarOperation::HalfPageUp => self.page(Command::MoveHalfPageUp, cx),
            FileSidebarOperation::FullPageDown => self.page(Command::MoveFullPageDown, cx),
            FileSidebarOperation::FullPageUp => self.page(Command::MoveFullPageUp, cx),
        };
        self.reconcile(cx.env, cx.windows);
        cx.out.redraw(Redraw::Needed);
        outcome
    }

    /// Moves the selection by one page for a host-owned sidebar.
    fn page(&mut self, command: Command, cx: &mut SidebarCx<'_>) -> FileSidebarOperationOutcome {
        let step = self.apply_owned(command, None, cx);
        debug_assert!(
            step.effects.is_empty(),
            "a page move asks no other part of the editor"
        );
        FileSidebarOperationOutcome::Applied
    }

    /// Takes the workspace request that the event loop must submit.
    pub(super) fn take_workspace_request(&mut self) -> Option<WorkspaceRequest> {
        self.tree.take_request()
    }

    /// Takes the Git status read that the bounded process service must run.
    pub(super) fn take_git_request(&mut self) -> Option<GitStatusRequest> {
        self.tree.take_git_request()
    }

    /// Applies one completed Git status read.
    ///
    /// A refused submission and a failed command both arrive as a typed
    /// failure. The tree keeps every row and every key, and it keeps the marks
    /// of the last successful read. A missing `git` command reaches the message
    /// line once for each session.
    ///
    /// One status read takes more than one command, so a step that needs a
    /// further command returns to the outbox instead of publishing.
    pub(super) fn apply_git(
        &mut self,
        result: Result<GitStatusRead, GitStatusFailure>,
        out: &mut Sinks,
    ) -> Redraw {
        let after_failure = self.tree.take_git_after_failure();
        // A passed bound of one submodule read leaves only that submodule
        // unchecked, and the read continues.
        let result = match (result, after_failure) {
            (Err(GitStatusFailure::Unavailable(_)), Some(read)) => Ok(read),
            (result, _) => result,
        };
        let failure = match result {
            Ok(GitStatusRead::Pending(request)) => {
                self.tree.resume_git_status(request);
                return Redraw::Skipped;
            }
            Ok(GitStatusRead::Published(snapshot)) => {
                let root = snapshot.root().as_path().to_path_buf();
                let committed = snapshot
                    .changed_files()
                    .into_iter()
                    .map(|(relative, state)| (root.join(relative.as_path()), state))
                    .collect();
                return match self.tree.apply_git_status(snapshot) {
                    GitPublication::Applied => {
                        self.committed = committed;
                        Redraw::Needed
                    }
                    GitPublication::Obsolete => Redraw::Skipped,
                };
            }
            Err(failure) => failure,
        };
        if failure == GitStatusFailure::CommandMissing && !self.git_reported {
            self.git_reported = true;
            out.message(GIT_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        Redraw::Skipped
    }

    /// Applies one coalesced burst of workspace filesystem changes.
    ///
    /// The burst names the directories that changed, so the file tree reads
    /// only those and keeps its expansion, its selection, and its first visible
    /// row. The rows change when those reads return, so the burst itself paints
    /// nothing. The effect asks for the check of every loaded buffer.
    ///
    /// Returns `None` for a burst of another workspace root.
    pub(super) fn apply_watch(
        &mut self,
        batch: &WatchBatch,
        env: &Env,
        windows: &Windows,
    ) -> Option<Step<TreeEffect>> {
        if batch.root().is_some_and(|root| root != env.root.as_ref()) {
            return None;
        }
        self.tree.apply_watch(batch);
        self.reconcile(env, windows);
        Some(effect(TreeEffect::WatchReload))
    }

    /// Reports that no watcher observes the workspace, once for each session.
    ///
    /// The editor stays fully usable: the refresh command reads the workspace
    /// again by hand. See `docs/files.md`.
    pub(super) fn report_watch_unavailable(&mut self, out: &mut Sinks) -> Redraw {
        if self.watch_reported {
            return Redraw::Skipped;
        }
        self.watch_reported = true;
        out.message(WATCH_MISSING_NOTE, MessageLevel::Warning);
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
    pub(super) fn report_watch_coverage(
        &mut self,
        coverage: WatchCoverage,
        out: &mut Sinks,
    ) -> Redraw {
        if coverage.is_complete() || self.watch_reported {
            return Redraw::Skipped;
        }
        self.watch_reported = true;
        out.message(
            watch_coverage_note(coverage, watch_limit_setting()),
            MessageLevel::Warning,
        );
        Redraw::Needed
    }
}

/// Returns the step that asks the coordinator for one effect.
fn effect(effect: TreeEffect) -> Step<TreeEffect> {
    Step {
        redraw: Redraw::Skipped,
        effects: super::effect::Effects::one(effect),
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
