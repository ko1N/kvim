//! The visible editor state and the pure transitions of the event loop.
//!
//! [`Session`] owns every value that the terminal shows: the loaded buffers,
//! the window tree, the editing state, the input resolver, the active search,
//! the open prompt, the last message, and the bounded log of every report that
//! the editor made. It performs no filesystem work, no
//! process work, and no language work, so the event loop stays inside the
//! latency budget of `docs/responsiveness.md`.
//!
//! A file command builds one [`FileRequest`] and puts it in the outbox. The
//! event loop takes that request, hands it to the bounded worker service, and
//! returns the typed result to [`Session::apply_file_result`]. See
//! `docs/files.md`.
//!
//! A buffer that a language adapter serves builds one [`AnalysisRequest`] on
//! the same path. The result reaches [`Session::apply_analysis_result`], which
//! rejects a result for an obsolete buffer version. Parsing therefore never
//! runs on the event loop. See `docs/language-services.md`.
//!
//! A yank, a delete, and a change write the unnamed register, and a paste reads
//! the system clipboard. Both directions leave the event loop through
//! [`Session::take_clipboard_request`] and return through
//! [`Session::apply_clipboard_result`], so no clipboard command ever runs on
//! this path. See `docs/clipboard.md`.
//!
//! The session reads no clock. The event loop measures the elapsed time and
//! passes it in, which keeps every transition deterministic and testable.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::mem;
use std::num::NonZeroU8;
use std::num::NonZeroU16;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use tokio_util::sync::CancellationToken;

use kvim_clipboard::{ClipboardFailure, ClipboardNotice, ClipboardRead};
use kvim_core::{BufferRevision, CharPosition, EditTransaction, LineIndex, TextBuffer};
use kvim_editor::{
    AutoIndent, ColumnLimit, CommandContext, CommandOutcome, Cursor, EditContext, EditingState,
    MOTION_COUNT_MAX, MoveDirection, RegisterValue, Registers, SEARCH_QUERY_CHARS_MAX,
    SearchDirection, SearchQuery, Selection, Viewport, WindowState, selection_move_indent_line,
};
use kvim_input::{
    BindingScope, COMMAND_LINE_CHARS_MAX, Command, CommandAuthority, CommandLineCommand,
    EditedLine, InputContextSnapshot, LineChange, Mode, PasteText, PendingOperator, PromptEdit,
    PromptKind, Registry, Resolution, Resolver, StepBack, TreePrompt, WhichKeyRow, expand_path,
};
use kvim_language::{
    Analysis, AnalysisError, AnalysisInput, BufferSyntax, Diagnostic, DiagnosticSet,
    DiagnosticSeverity, DocumentPosition, FormatEdits, FormattedDocument, FormatterFailure,
    FormatterRequest, HighlightSpan, LanguageAdapter, LanguageEvent, LanguageFormatter,
    LanguageOutcome, LanguageRegistry, LanguageRequestId, LanguageServerId, LspError, Publication,
    ServerReport, SyntaxHighlighter, SyntaxTree, buffer_position, content_changes,
    document_position,
};
use kvim_path::{FileLocation, WORKTREE_PATH_BYTES_MAX, WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{ProcessOutput, ProcessRequest, WatchBatch, WatchCoverage, watch_limit_setting};
use kvim_settings::EditorSettings;
use kvim_terminal::{
    CellPosition, Chord, Key, KeyCode, PointerAction, PointerButton, PointerEvent, PointerWheel,
    PointerWheelDirection, TerminalEvent,
};
use kvim_ui::{
    BorderId, Cell, CloseOutcome, Dialog, DialogChoice, DialogKey, DialogPointerAction,
    DialogPointerButton, DialogPointerEvent, DialogStyles, Direction, HitTarget, LayoutChange,
    ListItem, ListViewport, Orientation, OverlayInput, PointerOverlay, RegionKind, SidebarSide,
    WindowId, contains_cell, hit_test,
};
use kvim_workspace::{
    Acceptance, BUFFERS_MAX, BufferId, BufferPathUpdate, Buffers, Candidate, DiffComparison,
    DiffTarget, DurableOutcome, EntryKind, ExternalChange, FileBuffer, FileIdentity, FileOperation,
    FilePath, FileRequest, FileResult, FileTarget, FileTree, GitStatusFailure, GitStatusRead,
    GitStatusRequest, MutationError, MutationOutcome, NamedEntry, OpenError, OpenRequest,
    OpenedFile, Overwrite, PICKER_QUERY_CHARS_MAX, PickerKind, PickerRequest, PickerResult,
    PickerSlot, PreviewKey, RELOAD_TARGETS_MAX, RecoveryLookup, ReloadOutcome, ReloadRequest,
    ReloadTarget, ReloadTrigger, ReloadedBuffer, SCRATCH_BUFFER_NAME, SaveApplyOutcome,
    SaveAsRequest, SaveError, SaveIntent, SaveRequest, SavedBuffer, TREE_SEARCH_CHARS_MAX,
    TakenDestination, TransferMode, WorkspaceRequest, WorkspaceResult, WorktreeDiffFailure,
    WorktreeDiffRead, WorktreeDiffRequest, WriteNotice, render_content,
};

use super::buffer_view::text_surface_geometry;
use super::changes::ChangeSection;
use super::chrome::shell_areas;
use super::clipboard::{ClipboardAccess, ClipboardStep, SessionClipboard, register_value};
use super::completion::{
    CompletionCycle, CompletionOutcome, LineCompletion, PathContext, command_line_candidates,
    completion_menu_layout,
};
use super::diagnostics::{HOST_BUFFER_NAME, HostReportRequest, HostWorkspace};
use super::embed::{
    CursorRequest, CursorShape, EditorAccess, EditorEvent, EditorInstanceId, EditorOutbox,
    EditorPresentation, EventReservation, GeometryError, InputRequest, PublishedEvent, Reduction,
    ReductionOutcome, Refusal, fits,
};
use super::file_sidebar::{
    FileRow, FileSidebarClipboardOperation, FileSidebarClipboardOutcome,
    FileSidebarClipboardRefusal, FileSidebarInput, FileSidebarOperation,
    FileSidebarOperationOutcome, FileSidebarOutcome,
};
use super::jumps::{JumpDirection, JumpEntry, JumpStep};
use super::language::{
    AcceptedQuery, AfterSave, Answer, DiagnosticJump, Float, FormatOnSave, LanguageNotice,
    LanguageQuery, LanguageRequest, LanguageRequestKind, LanguageState, NamedPath, Origin, OwnSave,
    PendingPosition, PendingQuery, QueryPurpose, QueryState, Refusal as LanguageRefusal, formatter,
    jump_target,
};
use super::log::{EditorLog, LOG_BUFFER_NAME, LogSource};
use super::notify::NotificationBoard;
use super::overlay::WhichKeyView;
use super::picker::{PickerFailure, PickerState, RIPGREP_MISSING_NOTE, picker_areas};
use super::pointer::source_at_cell;
use super::recent_buffers::RecentBuffers;
use super::review::{ReviewOutcome, ReviewSurface};
use super::source_change_emphasis::{
    SourceChangeEmphasis, SourceChangeEmphasisRefusal, SourceChangeGeneration,
};
use super::source_presentation::{
    SourcePresentation, SourcePresentationRefusal, source_area, source_viewport_first_row,
};
use super::theme::Theme;
use super::tree::{
    GitPublication, TREE_NAME_BYTES_MAX, TREE_TITLE_ROWS, TreeChange, TreeMatchOutcome, TreeMotion,
    TreeRefusal, TreeSidebar, delete_question, home_label, overwrite_question, tree_body_geometry,
};
use super::window::{WindowOutcome, Windows};

pub(crate) use waiting::StoppedWork;
use waiting::{SaveWait, Wait};
pub use waiting::{UnconfirmedWrite, WAIT_NOTICE_DELAY};

/// The largest message that the message line keeps, in characters.
///
/// Every message comes from a bounded label or from a typed error, so the bound
/// only protects the line against an unexpectedly long path.
pub const MESSAGE_CHARS_MAX: usize = 512;

/// Converts one terminal-neutral Kvim key to the dialog vocabulary.
fn dialog_key(key: Key) -> DialogKey {
    match (key.chord(), key.code()) {
        (Chord::Plain, KeyCode::Char(value)) => DialogKey::Char(value),
        (Chord::Plain, KeyCode::Left) => DialogKey::Left,
        (Chord::Plain, KeyCode::Right) => DialogKey::Right,
        (Chord::Plain, KeyCode::Up) => DialogKey::Up,
        (Chord::Plain, KeyCode::Down) => DialogKey::Down,
        (Chord::Plain, KeyCode::Enter) => DialogKey::Enter,
        (Chord::Plain, KeyCode::Esc) => DialogKey::Esc,
        (Chord::Ctrl, KeyCode::Char('c' | 'C')) => DialogKey::CtrlC,
        (Chord::Plain | Chord::Ctrl | Chord::CtrlAlt, _) => DialogKey::Unsupported,
    }
}

/// Converts one terminal-neutral Kvim pointer event to the dialog vocabulary.
fn dialog_pointer_event(pointer: PointerEvent) -> DialogPointerEvent {
    let position = pointer.position();
    let button = |button| match button {
        PointerButton::Left => DialogPointerButton::Primary,
        PointerButton::Right => DialogPointerButton::Secondary,
        PointerButton::Middle => DialogPointerButton::Middle,
    };
    let action = match pointer.action() {
        PointerAction::Motion => DialogPointerAction::Motion,
        PointerAction::Press(value) => DialogPointerAction::Press(button(value)),
        PointerAction::Release(value) => DialogPointerAction::Release(button(value)),
        PointerAction::Drag(value) => DialogPointerAction::Drag(button(value)),
        PointerAction::Wheel(_) => DialogPointerAction::Wheel,
    };
    DialogPointerEvent {
        cell: Cell::new(position.column(), position.row()),
        action,
    }
}

/// The name of the buffer analysis in the editor log.
///
/// A job name holds no buffer name and no path, so every repeat of one outcome
/// carries the same text and collapses into one entry. See
/// `docs/responsiveness.md`.
pub(super) const JOB_ANALYSIS: &str = "analysis";

/// The name of the path-completion walk in the editor log.
pub(super) const JOB_WALK: &str = "walk";

/// The name of the external formatter in the editor log.
const JOB_FORMATTER: &str = "formatter";

/// The outcome of one result that a newer buffer version displaced.
///
/// Every job that a buffer version gates names this same outcome, so a reader
/// searches one text for every obsolete result.
pub(super) const JOB_OBSOLETE: &str = "rejected: the buffer changed";

/// The outcome of one analysis that the bounded worker service refused.
pub(super) const JOB_REFUSED: &str = "refused: the worker service accepted no job";

/// The report that the message line shows while one host probe runs.
///
/// The probe reads the executable search path for every declared program, so
/// the command answers later than a command that reads editor state alone. The
/// message names that wait, and the editor stays fully usable during it. See
/// `docs/architecture.md`.
const HOST_REPORT_RUNNING: &str = "the host report is running; its buffer opens when it answers";

/// Whether the visible state changed and the terminal needs a new frame.
///
/// kvim renders only after a visible state change. It runs no unconditional
/// frame loop. See `docs/responsiveness.md`.
///
/// Every publication path of the session marks its answer `#[must_use]`. A
/// dropped [`Redraw::Needed`] leaves a changed message, marker, or overlay off
/// the screen until an unrelated event paints the next frame, so the compiler
/// refuses the drop instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Redraw {
    /// The visible state changed.
    Needed,
    /// The visible state is unchanged.
    Skipped,
}

impl Redraw {
    /// Returns [`Redraw::Needed`] when either side needs a new frame.
    #[must_use]
    pub const fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Skipped, Self::Skipped) => Self::Skipped,
            _ => Self::Needed,
        }
    }
}

/// Whether the editor keeps reading terminal events.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunState {
    /// The editor keeps running.
    Running,
    /// The editor closed its last window and shuts down.
    Finished,
}

/// Whether one typed command protects unsaved changes or discards them.
///
/// `:q` and `:qa` refuse, `:e` asks, and `:q!`, `:qa!`, and `:e!` discard at
/// once, because only the user can decide to lose work. See `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnsavedChanges {
    /// Keep the unsaved changes: a quit refuses, and a reload asks first.
    Protect,
    /// Discard the unsaved changes without a question.
    Discard,
}

/// Which command a refused quit names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuitScope {
    /// `:q` on the last window.
    Window,
    /// `:qa`.
    All,
}

/// What the editor does when the removed buffer was the only loaded one.
///
/// With [`OtherWindows`], this is the whole difference between closing a buffer
/// and unloading one. Every other step of the removal is shared. See
/// `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LastBuffer {
    /// Open the scratch buffer and keep the editor open, like `<leader>x`.
    OpenScratch,
    /// End the editor, like Neovim's `:q`.
    CloseEditor,
}

/// What happens to the unfocused windows that show the removed buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OtherWindows {
    /// Close each of them, like Neovim's `:bd`.
    Close,
    /// Show the replacement buffer in each of them.
    Follow,
}

impl LastBuffer {
    /// Returns the message that the completed removal writes.
    const fn note(self) -> &'static str {
        match self {
            Self::OpenScratch => "the buffer is unloaded",
            Self::CloseEditor => "the buffer is closed",
        }
    }
}

/// The file operation that the editor waits for.
///
/// The editor runs one file operation at a time, so a second request cannot
/// apply an obsolete result over a newer buffer state.
#[derive(Debug, Eq, PartialEq)]
enum PendingFile {
    /// One change of the file tree runs. It is a file operation too, so no save
    /// runs beside it.
    TreeChange {
        kind: tree_change::ChangeKind,
        /// The name of the first entry that the change acts on.
        name: String,
        /// The first named entry, as the report of the editor's end names it.
        path: PathBuf,
        /// What the worker tells an editor that ended before the result.
        notice: WriteNotice,
        /// Whether input still waits for the change.
        wait: SaveWait,
    },
    /// One ordinary file is loading.
    Open {
        /// The editor window that asked, which shows the file.
        window: WindowId,
        /// The cursor target inside the file, for a jump. A failed open drops
        /// it together with the request.
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup file is loading beside its construction scratch.
    InitialOpen {
        scratch: BufferId,
        revision: BufferRevision,
    },
    /// One file is loading for atomic source-change emphasis.
    SourceChangeOpen {
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One loaded clean file is refreshing for atomic source-change emphasis.
    SourceChangeReload {
        target: PendingReload,
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One file is loading for an atomic source presentation.
    SourcePresentation(SourcePresentation),
    /// One buffer is saving.
    Save {
        /// The buffer that the save belongs to.
        buffer: BufferId,
        /// The step that follows the save.
        then: AfterSave,
        /// The format state that the save report names.
        format: FormatBeforeSave,
        /// The write of every modified buffer that this save belongs to.
        run: Option<SaveAllRun>,
        /// What the save writes.
        goal: SaveGoal,
        /// Whether the step after the save still follows it.
        wait: SaveWait,
        /// What the worker reports about the write.
        notice: WriteNotice,
        /// The buffer revision that the write holds.
        revision: BufferRevision,
    },
    /// Loaded buffers are checked against their files.
    Reload {
        /// The buffers that the result may replace, bounded by the buffer list.
        targets: Vec<PendingReload>,
        /// Who asked for the check.
        origin: ReloadOrigin,
    },
}

/// The most writes that can wait when one more closing save arrives.
///
/// The bound follows from the structure: one write of a plain command, and one
/// write of a closing save that `Ctrl-C` released. A further closing save is
/// refused. A write of every modified buffer keeps the writes to a named path,
/// of which these two sources make at most two.
const WAITING_WRITES_MAX: usize = 2;

/// The file operations of the user that wait for the running file operation.
///
/// A closing save also waits for the format of an earlier save. The writes run
/// first, in their order, and then the one operation that input waits for.
#[derive(Debug, Default, Eq, PartialEq)]
struct Waiting {
    /// The writes that input does not wait for, unless one of them quits.
    writes: VecDeque<WaitingWrite>,
    /// The operation that input waits for.
    blocking: Option<BlockingFile>,
}

impl Waiting {
    /// Reports whether the editor quits after one of the writes.
    fn write_quits(&self) -> bool {
        self.writes.iter().any(WaitingWrite::quits)
    }
}

/// One write that waits and that input does not wait for.
#[derive(Debug, Eq, PartialEq)]
enum WaitingWrite {
    /// The save of one buffer, which keeps its window.
    Buffer {
        buffer: BufferId,
        step: SaveStep,
        run: Option<SaveAllRun>,
    },
    /// The write of every modified buffer.
    All { intent: SaveIntent, end: RunEnd },
}

impl WaitingWrite {
    /// Reports whether the editor quits after this write.
    pub(super) fn quits(&self) -> bool {
        matches!(
            self,
            Self::All {
                end: RunEnd::Quit,
                ..
            } | Self::Buffer {
                run: Some(SaveAllRun {
                    end: RunEnd::Quit,
                    ..
                }),
                ..
            }
        )
    }
}

/// One operation that waits for a file operation or a save, and that input
/// waits for (D-017).
#[derive(Debug, Eq, PartialEq)]
enum BlockingFile {
    /// One file opens.
    Open { path: FilePath, target: OpenTarget },
    /// One buffer reads its file again.
    Reload {
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// One window closes, as `:q`, `:q!`, and the window close key ask.
    CloseWindow {
        region: WindowId,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// The editor ends, as `:qa` and `:qa!` ask.
    QuitAll { unsaved: UnsavedChanges },
    /// One buffer leaves the buffer list.
    RemoveBuffer { buffer: BufferId, last: LastBuffer },
    /// One change of the file tree.
    TreeChange {
        change: TreeChange,
        overwrite: Overwrite,
    },
    /// One save that closes a window after it completes.
    CloseSave {
        buffer: BufferId,
        window: WindowId,
        step: SaveStep,
    },
}

/// Where the file of one ordinary open goes.
#[derive(Debug, Eq, PartialEq)]
enum OpenTarget {
    /// The window that asked, with the cursor target of a jump.
    Window {
        window: WindowId,
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup, which replaces its unchanged scratch buffer.
    Startup {
        scratch: BufferId,
        revision: BufferRevision,
    },
}

/// Where the path of one command line came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PathSyntax {
    /// The user typed it, so its forms expand.
    Typed,
    /// A host passed the command in a call, so the path names itself.
    Literal,
}

/// The step that a waiting save starts with.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SaveStep {
    /// The save formats first when its buffer asks.
    Format(SaveIntent),
    /// No format runs, or it already ended with this state.
    Write(FormatBeforeSave, SaveGoal),
}

/// What one save writes.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SaveGoal {
    /// The file of the buffer, as `:w` and `:w!` ask.
    Own(SaveIntent),
    /// The file of the buffer, over exactly the content that the user
    /// approved to lose (D-009).
    Approved(FileIdentity),
    /// The path that `:w <path>` named.
    Path {
        path: FilePath,
        /// The path text of the user, which every message shows.
        typed: PathBuf,
        intent: SaveIntent,
        /// Whether the format before this save already ran or has nothing to
        /// do.
        formatted: bool,
    },
}

/// The write of every modified buffer, which runs one save at a time.
///
/// The editor runs one file operation at a time, so the run keeps the buffers
/// that still wait for their save. The buffer list bounds itself at
/// [`BUFFERS_MAX`] entries, so the queue needs no bound of its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SaveAllRun {
    /// The buffers that still wait for their save, in queue order.
    remaining: Vec<BufferId>,
    /// The buffers that the run wrote.
    written: usize,
    /// The writes that failed. The run goes on past each one, as in Neovim.
    failures: Option<RunFailures>,
    /// The modified buffers that hold no file name, so the run skips them.
    unnamed: usize,
    /// The refusals that each write passes over.
    intent: SaveIntent,
    /// What follows the run.
    end: RunEnd,
}

/// The failed writes of one run. The editor log holds the text of each one.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RunFailures {
    /// The message of the first failure.
    first: String,
    /// The number of later failures.
    others: usize,
}

impl SaveAllRun {
    fn record_failure(&mut self, message: &str) {
        match &mut self.failures {
            Some(failures) => failures.others = failures.others.saturating_add(1),
            None => {
                self.failures = Some(RunFailures {
                    first: message.to_owned(),
                    others: 0,
                });
            }
        }
    }

    /// Reports whether a modified buffer stays unsaved for a reason that the
    /// report must name.
    const fn is_incomplete(&self) -> bool {
        self.failures.is_some() || self.unnamed > 0
    }

    /// Returns the report of the complete run, or `None` when it has nothing to
    /// say.
    fn report(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.written > 0 {
            let noun = if self.written == 1 {
                "buffer"
            } else {
                "buffers"
            };
            parts.push(format!("{} {noun} written", self.written));
        }
        if let Some(RunFailures { first, others }) = &self.failures {
            parts.push(first.clone());
            match others {
                0 => {}
                1 => parts.push("1 more buffer not saved".to_owned()),
                others => parts.push(format!("{others} more buffers not saved")),
            }
        }
        match self.unnamed {
            0 => {}
            1 => parts.push("1 buffer holds no file name".to_owned()),
            unnamed => parts.push(format!("{unnamed} buffers hold no file name")),
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// What follows the write of every modified buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RunEnd {
    /// The editor stays, as for `:wa`.
    Stay,
    /// The editor quits as `:qa` does, as for `:wqa`. Input waits for such a
    /// run (D-017).
    Quit,
}

/// Whether one save of a write of every modified buffer wrote its file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SaveRun {
    Written,
    /// The user kept the file that changed on disk.
    Kept,
}

/// What the save report names about the format that ran before it.
///
/// The save writes the message line after the format, so a format that writes
/// its own message loses it to the save report. The format therefore hands its
/// state to the save, and the save names that state beside its own result. The
/// note qualifies a message that every save writes, so it adds no message and
/// repeats none. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FormatBeforeSave {
    /// The save reports its own result alone.
    ///
    /// The formatter produced the content that the save writes, the buffer
    /// already matched its formatter, or no format ran before this save.
    Silent,
    /// The host holds no such program, which is a normal state.
    NotInstalled,
    /// The formatter produced no usable document.
    Failed,
    /// The user stopped the format with `Ctrl-C`.
    Stopped,
}

impl FormatBeforeSave {
    /// Returns the state that one failed run of an external formatter leaves.
    ///
    /// An obsolete answer stays silent. The user typed while the formatter ran,
    /// and the save writes exactly the content that the user typed.
    #[must_use]
    const fn of(failure: FormatterFailure) -> Self {
        match failure {
            FormatterFailure::NotInstalled => Self::NotInstalled,
            FormatterFailure::Unavailable => Self::Failed,
            FormatterFailure::Obsolete => Self::Silent,
        }
    }

    /// Returns the reason that the save report names after its own result.
    #[must_use]
    const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Silent => None,
            Self::NotInstalled => Some(FORMATTER_MISSING_NOTE),
            Self::Failed => Some(FORMATTER_FAILED_NOTE),
            Self::Stopped => Some(FORMATTER_STOPPED_NOTE),
        }
    }

    /// Returns the level of the save report that carries this state.
    ///
    /// A formatter that the host does not hold is a normal state, so the save
    /// keeps the level of an ordinary report. A formatter that refused the
    /// document needs attention.
    #[must_use]
    const fn level(self) -> MessageLevel {
        match self {
            Self::Silent | Self::NotInstalled | Self::Stopped => MessageLevel::Info,
            Self::Failed => MessageLevel::Warning,
        }
    }
}

/// Who asked for one reload check.
///
/// A check that the user typed reports its outcome. A background check reports
/// only an external change that the editor cannot follow, so a workspace that
/// changes often never fills the message line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReloadOrigin {
    /// A source-change request requires current on-disk text.
    SourceChange,
    /// The user typed `:e` or `:e!`.
    Command,
    /// `:q!` discards the changes of a buffer, so its file is read again.
    Discard,
    /// The workspace watcher reported a change.
    Watch,
}

/// Whether one queued reload may replace text that no file holds.
///
/// This is the safety rule of the reload path. Only `:e!` reaches
/// [`UnsavedText::Discard`], because only the user can decide to lose work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnsavedText {
    /// The reload must never replace it, so a modified buffer keeps its text.
    Keep,
    /// The user asked to discard it, which `:e!` does.
    Discard,
}

/// One buffer that waits for the outcome of a reload check.
///
/// The recorded target and version form the publication gate. A buffer that
/// moved or changed while the check ran makes the outcome obsolete.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingReload {
    /// The buffer that the outcome belongs to.
    buffer: BufferId,
    /// The file target at the moment that the request left.
    target: FileTarget,
    /// The buffer revision at the moment that the request left.
    revision: BufferRevision,
    /// Whether the reload may replace unsaved text.
    unsaved: UnsavedText,
}

/// The system clipboard operation that the editor waits for.
///
/// The session runs one clipboard operation at a time. A newer operation
/// resolves the operation that it displaces, so a deferred paste can never
/// wait for a result that no longer arrives.
#[derive(Debug)]
enum ClipboardWork {
    /// The system clipboard receives this unnamed-register value.
    Copy(RegisterValue),
    /// This paste runs after the system clipboard read resolves.
    Paste(PendingPaste),
}

/// One paste that a key named.
#[derive(Debug)]
struct PendingPaste {
    /// The paste command that the key named.
    command: Command,
    /// The count that the key named.
    count: Option<NonZeroU32>,
    /// The register that the key named, which is always the unnamed one.
    ///
    /// A paste that names another register reads that register directly and
    /// starts no clipboard work, so only `None` and `"` arrive here.
    register: Option<char>,
    /// Where the paste lands, or `None` while the file sidebar holds the keys.
    target: Option<PasteTarget>,
}

/// The place and the editing state of one paste at the moment of its key.
///
/// The paste lands there, also when a background answer moved the focus or the
/// cursor while the clipboard read ran (D-017).
#[derive(Debug)]
struct PasteTarget {
    origin: Origin,
    view: WindowState,
    editing: EditingState,
}

/// How far the pending system clipboard operation has progressed.
///
/// A command exists only while an operation holds it, and an operation waits
/// for an output only after the event loop took that command. The variants
/// carry the command and the operation together, so neither half can exist
/// without the other. Every transition below is a method, so no caller writes
/// the progression by hand.
#[derive(Debug)]
enum ClipboardActivity {
    /// No clipboard operation runs.
    Idle,
    /// One operation waits for the event loop to take its command.
    Queued {
        /// The command that the bounded process service must run.
        request: ProcessRequest,
        /// The operation that the output of that command finishes.
        work: ClipboardWork,
    },
    /// One operation waits for the output of the command that it handed over.
    Running {
        /// The operation that the output finishes.
        work: ClipboardWork,
    },
}

impl ClipboardActivity {
    /// Holds one operation until the event loop takes its command.
    fn queue(&mut self, request: ProcessRequest, work: ClipboardWork) {
        *self = Self::Queued { request, work };
    }

    /// Hands the queued command over and waits for its output.
    ///
    /// Returns the command exactly once, because the operation leaves the
    /// queued state with it.
    fn dispatch(&mut self) -> Option<ProcessRequest> {
        match std::mem::replace(self, Self::Idle) {
            Self::Queued { request, work } => {
                *self = Self::Running { work };
                Some(request)
            }
            // A running operation already handed its command over.
            Self::Running { work } => {
                *self = Self::Running { work };
                None
            }
            Self::Idle => None,
        }
    }

    /// Ends the activity and returns the operation that it held.
    ///
    /// A queued command that no one took never runs, which is exactly what a
    /// displaced operation needs.
    fn finish(&mut self) -> Option<ClipboardWork> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Queued { work, .. } | Self::Running { work } => Some(work),
        }
    }
}

/// The reason that one file request produced no result.
///
/// The event loop maps every runtime failure onto one of these values, so the
/// session never reads an error message text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileRequestFailure {
    /// The bounded runtime held no free permit or result slot.
    Saturated,
    /// A newer request or the shutdown cancelled this request.
    Cancelled,
    /// The operation passed its deadline.
    Timeout,
}

impl FileRequestFailure {
    /// Returns the message that the message line shows.
    const fn message(self) -> &'static str {
        match self {
            Self::Saturated => "the editor is busy; try the file operation again",
            Self::Cancelled => "the file operation was cancelled",
            Self::Timeout => "the file operation passed its deadline",
        }
    }
}

/// The reason that one host probe produced no report.
///
/// The event loop maps every runtime failure onto one of these values, so the
/// session never reads an error message text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostProbeFailure {
    /// The bounded runtime held no free permit or result slot.
    Saturated,
    /// A newer request or the shutdown cancelled this probe.
    Cancelled,
    /// The probe passed its deadline.
    Timeout,
}

impl HostProbeFailure {
    /// Returns the message that the message line shows.
    const fn message(self) -> &'static str {
        match self {
            Self::Saturated => "the editor is busy; run the host report again",
            Self::Cancelled => "the host report was cancelled",
            Self::Timeout => "the host report passed its deadline",
        }
    }
}

/// The text that one analysis job describes.
///
/// The two kinds share one worker slot, one highlighter, and one publication
/// path. Each one carries the identity that its own transition rejects an
/// obsolete answer by: the buffer revision of an open file, or the
/// [`PreviewKey`] of one picker row.
#[derive(Clone, Debug, Eq, PartialEq)]
enum AnalysisTarget {
    /// One open buffer, at the revision that the job read.
    Buffer {
        /// The buffer that the job analyzes.
        buffer: BufferId,
        /// The revision whose text the job read.
        revision: BufferRevision,
    },
    /// The preview text of one picker row.
    Preview(PreviewKey),
}

impl AnalysisTarget {
    /// Reports whether the job analyzes the text of one named buffer.
    fn analyzes(&self, buffer: BufferId) -> bool {
        match self {
            Self::Buffer { buffer: named, .. } => *named == buffer,
            Self::Preview(_) => false,
        }
    }
}

/// One analysis job that the bounded worker service runs.
///
/// The session builds the job and never runs it, so parsing stays off the
/// terminal event loop. See `docs/language-services.md`.
pub struct AnalysisRequest {
    target: AnalysisTarget,
    adapter: &'static dyn LanguageAdapter,
    input: AnalysisInput,
    /// The highlighter that the session owns.
    ///
    /// One analysis runs at a time, so the jobs share one highlighter and every
    /// later analysis of a language reuses its compiled query. The lock is free
    /// whenever a job starts, because the publication gate admits one analysis.
    highlighter: Arc<Mutex<SyntaxHighlighter>>,
}

impl AnalysisRequest {
    /// Returns the buffer that the job analyzes, or `None` for a picker
    /// preview.
    #[must_use]
    pub const fn buffer(&self) -> Option<BufferId> {
        match self.target {
            AnalysisTarget::Buffer { buffer, .. } => Some(buffer),
            AnalysisTarget::Preview(_) => None,
        }
    }

    /// Parses the source and collects the highlight spans.
    ///
    /// The call runs on the worker service. It checks the cancellation token,
    /// so a superseded job stops as early as the parser allows.
    #[must_use]
    pub fn run(self, cancellation: &CancellationToken) -> AnalysisResult {
        let mut highlighter = self
            .highlighter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        AnalysisResult {
            target: self.target,
            outcome: self
                .adapter
                .analyze(&self.input, &mut highlighter, cancellation),
        }
    }
}

/// The result of one analysis job.
///
/// Highlighting is decoration, so a typed failure renders plain text and
/// changes no buffer content.
pub struct AnalysisResult {
    target: AnalysisTarget,
    outcome: Result<Analysis, AnalysisError>,
}

/// The analysis state of one buffer.
///
/// The holder keeps the newest accepted result and the tree that the next parse
/// reuses. The reuse entry carries the buffer version that its tree describes,
/// so a version that the session did not move the tree over cannot serve a
/// later parse.
#[derive(Debug, Default)]
pub(super) struct BufferAnalysis {
    syntax: BufferSyntax,
    reuse: Option<(BufferRevision, SyntaxTree)>,
}

impl BufferAnalysis {
    /// Returns the highlight spans of the newest accepted result.
    pub(super) fn highlights(&self) -> &[HighlightSpan] {
        self.syntax.highlights()
    }
}

/// The severity of one message-line entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageLevel {
    /// The editor rejected a command.
    Error,
    /// The command succeeded, but the result needs attention.
    Warning,
    /// The message reports a normal result.
    Info,
}

/// Clips one text to the [`MESSAGE_CHARS_MAX`] characters accepted internally.
fn clip_message_line(text: impl Into<String>) -> String {
    let text = text.into();
    if text.chars().count() <= MESSAGE_CHARS_MAX {
        return text;
    }
    text.chars().take(MESSAGE_CHARS_MAX).collect()
}

/// Reports whether one operation can replace the entry of a destination.
///
/// A create writes one new entry, and a delete names no destination, so neither
/// offers an overwrite. See `docs/files.md`.
fn replaces_an_entry(operation: &FileOperation) -> bool {
    matches!(
        operation,
        FileOperation::Rename { .. } | FileOperation::Transfer { .. }
    )
}

/// Returns the cursor shape that one editor mode asks for.
///
/// Insert mode asks for a vertical bar, and every other mode asks for a block.
/// The host decides whether to apply the request. See `docs/windows.md`.
const fn cursor_shape(mode: Mode) -> CursorShape {
    match mode {
        Mode::Insert => CursorShape::Bar,
        Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock => CursorShape::Block,
    }
}

/// Returns the direction that one focus command names.
///
/// Only a focus command can reach the outer edge of this editor, so the window
/// commands that resize, split, and close name no direction here.
const fn focus_direction(command: Command) -> Option<Direction> {
    match command {
        Command::FocusWindowLeft => Some(Direction::Left),
        Command::FocusWindowDown => Some(Direction::Down),
        Command::FocusWindowUp => Some(Direction::Up),
        Command::FocusWindowRight => Some(Direction::Right),
        _ => None,
    }
}

/// One message-line entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Message {
    /// The text of the message, bounded by [`MESSAGE_CHARS_MAX`].
    pub(super) text: String,
    /// The severity of the message.
    pub(super) level: MessageLevel,
    /// Whether the message reports a finished save, which a normal language
    /// state never replaces.
    save_report: bool,
    /// Whether this is an error that no key followed yet.
    unread: bool,
    /// Whether the message names a running wait, and ends with it.
    wait_notice: bool,
}

impl Message {
    /// Creates a message and clips it to [`MESSAGE_CHARS_MAX`] characters.
    fn new(text: impl Into<String>, level: MessageLevel) -> Self {
        Self {
            text: clip_message_line(text),
            level,
            save_report: false,
            unread: level == MessageLevel::Error,
            wait_notice: false,
        }
    }

    pub(super) const fn is_unread(&self) -> bool {
        self.unread
    }

    pub(super) const fn is_wait_notice(&self) -> bool {
        self.wait_notice
    }

    /// Returns the text of the message.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the severity of the message.
    #[must_use]
    pub const fn level(&self) -> MessageLevel {
        self.level
    }
}

/// The text and the cursor position that one new prompt line starts with.
///
/// The seed is the one place that decides where an opened prompt puts its
/// cursor, so a prompt that seeds text never spreads that decision over the
/// callers. See `docs/input-actions.md`.
#[derive(Debug)]
struct PromptSeed {
    /// The text that the line starts with.
    text: String,
    /// The cursor position, counted in characters of `text`.
    cursor: usize,
}

impl PromptSeed {
    /// Places the cursor after the whole text.
    ///
    /// A reader who opens a seeded prompt continues at the end of the seed,
    /// exactly as they continue after the text that they typed themselves.
    fn after(text: String) -> Self {
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    /// Places the cursor at the end of the stem of a file name.
    ///
    /// A reader who renames a file edits the stem more often than the
    /// extension, so the cursor opens where that edit starts.
    /// [`Path::file_stem`] already treats the leading dot of a dotfile as
    /// part of the name and not a separator, so `.gitignore` keeps its whole
    /// name as the stem and the cursor opens at its end, exactly like
    /// `Makefile`, which holds no dot at all. A name with more than one dot,
    /// such as `archive.tar.gz`, places the cursor before the LAST dot,
    /// because kvim holds no table of compound extensions such as `.tar.gz`
    /// to place it earlier, and such a table would be a second vocabulary to
    /// maintain. A name with no stem, such as `.` or `..`, places the cursor
    /// at the end; a submitted rename to such a name is later refused, but
    /// the seed builds before any check runs, so it must not panic. See
    /// `docs/files.md`.
    fn before_extension(text: String) -> Self {
        let cursor = Path::new(&text)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(text.as_str())
            .chars()
            .count();
        Self { text, cursor }
    }
}

/// Returns the largest number of characters that one prompt accepts.
///
/// A prompt reuses a byte bound here as a character count, not a byte count.
/// One character never encodes in fewer bytes than itself. Such a cap therefore
/// never stops a reader short of a text that the submission then accepts. A
/// text built from wide characters can still pass this cap and still meet the
/// byte bound at submission. That later refusal names the real limit, so the
/// reader learns the true bound instead of meeting a silent block while still
/// typing.
///
/// A rename prompt reads one entry name, so it takes [`TREE_NAME_BYTES_MAX`].
/// An add prompt reads one path, so it takes [`WORKTREE_PATH_BYTES_MAX`], the
/// bound of the whole path. The submission then applies the two bounds that one
/// path carries: every name meets [`TREE_NAME_BYTES_MAX`], and the number of
/// names meets the component bound of `kvim-path`. A path that meets both
/// bounds stays under this cap, so the cap blocks no acceptable path. See
/// `docs/files.md`.
const fn prompt_chars_max(kind: PromptKind) -> usize {
    match kind {
        PromptKind::CommandLine => COMMAND_LINE_CHARS_MAX,
        PromptKind::Search => SEARCH_QUERY_CHARS_MAX,
        PromptKind::Tree(TreePrompt::Search) => TREE_SEARCH_CHARS_MAX,
        PromptKind::Tree(TreePrompt::AddFile | TreePrompt::AddDirectory) => WORKTREE_PATH_BYTES_MAX,
        PromptKind::Tree(TreePrompt::Rename) => TREE_NAME_BYTES_MAX,
        PromptKind::Picker => PICKER_QUERY_CHARS_MAX,
    }
}

/// One open line prompt and the text that it holds.
///
/// The prompt is one [`EditedLine`] plus the vocabulary of this editor: the
/// kind that reads the line and the candidate list that a completion opens
/// over it. The line owns the text, the cursor, and every edit that applies at
/// that cursor, so a host reaches the identical rules through `kvim-input`. See
/// `docs/embedding.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PromptLine {
    /// The prompt that reads the line.
    pub(super) kind: PromptKind,
    /// The terminal counts cells, so the generic line-input painter converts
    /// this line's byte cursor at the rendering boundary.
    pub(super) line: EditedLine,
    /// The open completion of the line, while one candidate is written.
    ///
    /// The completion belongs to the prompt, so a closed prompt drops it and no
    /// caller keeps the two in step. See `docs/input-actions.md`.
    pub(super) completion: Option<LineCompletion>,
    /// The persistent viewport of the open completion candidate list.
    pub(super) completion_viewport: ListViewport,
}

impl PromptLine {
    /// Opens the line of one prompt over the text and the cursor of a seed.
    fn opened(kind: PromptKind, seed: PromptSeed) -> Self {
        Self {
            kind,
            line: EditedLine::opened_at(seed.text, seed.cursor, prompt_chars_max(kind))
                .expect("the seed meets the limit"),
            completion: None,
            completion_viewport: ListViewport::new(0),
        }
    }

    /// Applies one edit of a prompt to the line and closes a stale candidate
    /// list.
    ///
    /// A changed line leaves the written candidate in the text, so the next
    /// completion starts from the new line. A motion changes no text and
    /// therefore leaves an open completion as it is.
    fn apply(&mut self, edit: PromptEdit) -> LineChange {
        let change = self.line.apply(edit);
        if change == LineChange::TextChanged {
            self.completion = None;
        }
        change
    }

    /// Writes pasted or literal text into the line, up to its first line break.
    fn paste(&mut self, text: &str) -> LineChange {
        let change = self.line.insert_pasted(text);
        if change == LineChange::TextChanged {
            self.completion = None;
        }
        change
    }

    /// Writes one completion candidate into the line.
    ///
    /// The first call over one typed text asks `candidates` for the list of the
    /// line. Every later call cycles the open completion and asks nothing, so
    /// the candidates stay anchored to the text that the user typed and one
    /// cycle never narrows them.
    ///
    /// An empty candidate list changes nothing and reports nothing, because a
    /// text that names no command is a normal state of a line that the user
    /// still types.
    fn complete(
        &mut self,
        candidates: impl FnOnce(&str) -> Vec<String>,
        cycle: CompletionCycle,
    ) -> CompletionOutcome {
        let chars_max = self.line.chars_max();
        let completion = match self.completion.take() {
            Some(mut open) => {
                open.cycle(cycle);
                open
            }
            None => {
                let offered = candidates(self.line.text());
                let Some(open) = LineCompletion::open(self.line.text(), offered, chars_max, cycle)
                else {
                    return CompletionOutcome::Missed;
                };
                open
            }
        };
        let written = self.line.write(completion.selected().to_owned());
        debug_assert_eq!(
            written,
            LineChange::TextChanged,
            "`LineCompletion::open` drops every candidate above the bound of the line"
        );
        let outcome = completion.outcome();
        self.completion = Some(completion);
        outcome
    }
}

/// The action that one confirmed question performs.
///
/// The editor holds one variant for each action that asks before it destroys
/// data. A variant names what the action destroys, never the staged operation,
/// because the world can change while the question waits. The confirmed arm
/// stages the operation again. See `docs/files.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ConfirmedAction {
    /// Remove the named workspace entries.
    DeleteEntries {
        /// The entries that the question named.
        entries: Vec<NamedEntry>,
    },
    /// Replace the entries of the named destinations.
    ///
    /// The variant holds the change as well, because the destinations name
    /// what the overwrite destroys, not what it writes there. The change
    /// already names every path, so it reads no tree state again.
    Overwrite {
        /// The change that the user asked for.
        change: TreeChange,
        /// The destinations that the question named, with the kind that the
        /// staging observed.
        destinations: Vec<TakenDestination>,
    },
    /// Replace a file that changed on disk with the buffer text (D-009).
    ///
    /// Only the `y` key answers yes. Every other answer keeps the file.
    OverwriteChanged {
        buffer: BufferId,
        /// The state of the file that the question is about.
        found: FileIdentity,
        /// The step that follows the save, also after the answer no.
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
    },
    /// Read the file of the named buffer again and lose its changes.
    DiscardOnReload {
        /// The buffer that the question named.
        buffer: BufferId,
    },
    /// Report one message on the message line.
    ///
    /// The tests of the confirmation itself read that message, so they need no
    /// workspace and no destructive action. The variant is a test seam, never
    /// editor behavior.
    #[cfg(test)]
    Report,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum YesNo {
    Yes,
    No,
}

/// One open confirmation and the action that waits for it.
///
/// The generic dialog owns bounded content, safe focus, and every answer rule.
/// The private action stays beside it so an answer can never name editor work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Confirmation {
    face: QuestionFace<YesNo>,
    action: ConfirmedAction,
}

const YES_NO: Answers<YesNo> = Answers {
    keys: &[('y', YesNo::Yes), ('n', YesNo::No)],
    safe: YesNo::No,
};

impl Confirmation {
    #[cfg(test)]
    pub(super) fn question(&self) -> &str {
        self.face
            .dialog()
            .expect("a confirmation always holds a dialog")
            .question()
    }

    #[cfg(test)]
    fn focused_answer(&self) -> YesNo {
        *self
            .face
            .dialog()
            .expect("a confirmation always holds a dialog")
            .focused_identity()
    }
}

/// The one question that waits for a named choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum OpenQuestion {
    /// A yes or no question before an action destroys data.
    Confirm(Confirmation),
    /// The question about one crash-recovery record.
    Recovery(RecoveryQuestion),
}

impl OpenQuestion {
    pub(super) fn render(
        &self,
        target: &mut CellBuffer,
        editor: Rect,
        body: Rect,
        styles: DialogStyles,
        rows_style: Style,
    ) {
        match self {
            Self::Confirm(confirmation) => {
                confirmation
                    .face
                    .render(target, editor, body, styles, rows_style);
            }
            Self::Recovery(question) => {
                question
                    .face
                    .render(target, editor, body, styles, rows_style);
            }
        }
    }

    fn invalidate(&self) {
        match self {
            Self::Confirm(confirmation) => confirmation.face.invalidate(),
            Self::Recovery(question) => question.face.invalidate(),
        }
    }

    fn awaits_frame(&self) -> bool {
        match self {
            Self::Confirm(confirmation) => confirmation.face.awaits_frame(),
            Self::Recovery(question) => question.face.awaits_frame(),
        }
    }

    #[cfg(test)]
    fn confirmation(&self) -> &Confirmation {
        match self {
            Self::Confirm(confirmation) => confirmation,
            Self::Recovery(_) => panic!("the open question asks about a recovery record"),
        }
    }

    #[cfg(test)]
    fn placement(&self) -> Option<kvim_ui::DialogPlacement<YesNo>> {
        self.confirmation().face.placement()
    }

    #[cfg(test)]
    pub(super) fn question(&self) -> &str {
        self.confirmation().question()
    }

    #[cfg(test)]
    fn focused_answer(&self) -> YesNo {
        self.confirmation().focused_answer()
    }
}

/// The outcome of one request to open a confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConfirmationRequest {
    /// The confirmation opened and waits for a named choice.
    Opened,
    /// Another confirmation waits already, so the editor opened none.
    Refused,
}

/// The accepted search query and the matches that it produced.
///
/// The matches follow one buffer version. A later edit makes them obsolete, and
/// the session recomputes them before the next frame.
#[derive(Clone, Debug)]
pub(super) struct ActiveSearch {
    pub(super) query: SearchQuery,
    pub(super) matches: Vec<CharPosition>,
    buffer: BufferId,
    revision: BufferRevision,
}

/// Everything that one frame reads.
///
/// Semantic formatter availability and format-on-save state.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorFormatterStatus {
    /// No formatter serves the active buffer.
    Unavailable,
    /// A formatter serves the buffer, but format-on-save is disabled.
    AvailableDisabled,
    /// A formatter serves the buffer and format-on-save is enabled.
    AvailableEnabled,
}

/// Bounded counts of diagnostics for the active buffer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EditorDiagnosticSummary {
    pub errors: u16,
    pub warnings: u16,
    pub information: u16,
    pub hints: u16,
}

/// Semantic editor facts shared by facade publication and statusline rendering.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditorStatus<'a> {
    pub instance: EditorInstanceId,
    pub mode: Mode,
    pub path: Option<&'a WorktreeRelativePath>,
    /// The absolute path of a file outside the root, which `path` cannot name.
    pub outside: Option<&'a Path>,
    pub modified: bool,
    pub cursor: Cursor,
    pub access: EditorAccess,
    pub diagnostics: EditorDiagnosticSummary,
    pub formatter: EditorFormatterStatus,
}

impl EditorStatus<'_> {
    pub(super) const fn format_on_save(self) -> Option<FormatOnSave> {
        match self.formatter {
            EditorFormatterStatus::Unavailable => None,
            EditorFormatterStatus::AvailableDisabled => Some(FormatOnSave::Disabled),
            EditorFormatterStatus::AvailableEnabled => Some(FormatOnSave::Enabled),
        }
    }
}

fn diagnostic_summary(diagnostics: &[Diagnostic]) -> EditorDiagnosticSummary {
    let mut summary = EditorDiagnosticSummary::default();
    for diagnostic in diagnostics {
        let count = match diagnostic.severity {
            DiagnosticSeverity::Error => &mut summary.errors,
            DiagnosticSeverity::Warning => &mut summary.warnings,
            DiagnosticSeverity::Information => &mut summary.information,
            DiagnosticSeverity::Hint => &mut summary.hints,
        };
        *count = count.saturating_add(1);
    }
    summary
}

/// The visible state of one frame.
///
/// The borrow set keeps rendering a pure function of visible state: a renderer
/// cannot change the session through this value.
pub(super) struct Visible<'a> {
    pub(super) instance: EditorInstanceId,
    pub(super) access: EditorAccess,
    pub(super) area: Rect,
    pub(super) presentation: EditorPresentation,
    pub(super) theme: Theme,
    pub(super) settings: &'a EditorSettings,
    pub(super) windows: &'a Windows,
    /// The file-tree sidebar, which paints its own region.
    pub(super) tree: &'a TreeSidebar,
    /// The open picker, which covers every other region.
    pub(super) picker: Option<&'a PickerState>,
    /// The open review, which draws the body instead of the window tree.
    pub(super) review: Option<&'a ReviewSurface>,
    /// Every loaded buffer, because each window shows its own buffer.
    pub(super) buffers: &'a Buffers,
    /// The buffer that the editing state and the active search belong to.
    pub(super) active: BufferId,
    pub(super) analysis: &'a BTreeMap<BufferId, BufferAnalysis>,
    /// The language adapters of this build, which decide whether a buffer
    /// reports a format-on-save state.
    pub(super) languages: LanguageRegistry,
    /// The published diagnostics and the language-service state.
    pub(super) language: &'a LanguageState,
    pub(super) source_change_emphasis: Option<&'a SourceChangeEmphasis>,
    pub(super) source_presentation: Option<&'a SourcePresentation>,
    pub(super) editing: &'a EditingState,
    pub(super) search: Option<&'a ActiveSearch>,
    pub(super) prompt: Option<&'a PromptLine>,
    /// The open confirmation, which owns input above all underlying state.
    pub(super) confirmation: Option<&'a OpenQuestion>,
    pub(super) message: Option<&'a Message>,
    pub(super) float: Option<&'a Float>,
    /// The open which-key overlay, with the hints and the keys that reached
    /// them.
    pub(super) which_key: Option<WhichKeyView<'a>>,
    /// The notification board that the bottom-right overlay paints.
    pub(super) notifications: &'a NotificationBoard,
}

impl Visible<'_> {
    /// Returns the highlight spans of one buffer.
    ///
    /// An empty list renders plain text, which every unsupported, cancelled, or
    /// rejected analysis must also do.
    pub(super) fn highlights(&self, buffer: BufferId) -> &[HighlightSpan] {
        self.analysis
            .get(&buffer)
            .map_or(&[][..], BufferAnalysis::highlights)
    }

    /// Returns the diagnostics of one buffer, in ascending position order.
    ///
    /// An empty list renders no decoration and no sign, which every buffer
    /// without a language server also does.
    pub(super) fn diagnostics(&self, buffer: BufferId) -> &[Diagnostic] {
        self.language.diagnostics(buffer)
    }

    /// Returns the format-on-save state that the focused window shows.
    ///
    /// The state belongs to one buffer, so a focus change to a window over
    /// another buffer reports the state of that other buffer. A buffer that no
    /// formatter can format reports no state, because the state would promise
    /// an action that no save can perform.
    pub(super) fn focused_format_on_save(&self) -> Option<FormatOnSave> {
        self.status().format_on_save()
    }

    /// Returns the semantic facts that status publication and rendering share.
    pub(super) fn status(&self) -> EditorStatus<'_> {
        editor_status(EditorStatusContext {
            active: self.active,
            buffers: self.buffers,
            windows: self.windows,
            mode: self.editing.mode(),
            settings: self.settings,
            languages: self.languages,
            language: self.language,
            instance: self.instance,
            access: self.access,
        })
    }
}

struct EditorStatusContext<'a> {
    active: BufferId,
    buffers: &'a Buffers,
    windows: &'a Windows,
    mode: Mode,
    settings: &'a EditorSettings,
    languages: LanguageRegistry,
    language: &'a LanguageState,
    instance: EditorInstanceId,
    access: EditorAccess,
}

fn editor_status(context: EditorStatusContext<'_>) -> EditorStatus<'_> {
    let EditorStatusContext {
        active,
        buffers,
        windows,
        mode,
        settings,
        languages,
        language,
        instance,
        access,
    } = context;
    let Some(buffer) = buffers.get(active) else {
        unreachable!("the session always keeps the active buffer loaded");
    };
    let cursor = windows
        .state(windows.focused_window())
        .map_or(Cursor::ORIGIN, WindowState::cursor);
    let diagnostics = diagnostic_summary(language.diagnostics(active));
    // A formatting server holds no document of a file outside the root.
    let outside = buffer
        .target()
        .is_some_and(|target| target.contained().is_none());
    let formats = match formatter(languages, buffer.path()) {
        None => false,
        Some(LanguageFormatter::Server(_)) => !outside,
        Some(LanguageFormatter::External(_)) => true,
    };
    let formatter = if !formats {
        EditorFormatterStatus::Unavailable
    } else {
        let default = FormatOnSave::from_setting(settings.files.format_on_save);
        match language.format_on_save(active, default) {
            FormatOnSave::Disabled => EditorFormatterStatus::AvailableDisabled,
            FormatOnSave::Enabled => EditorFormatterStatus::AvailableEnabled,
        }
    };
    EditorStatus {
        instance,
        mode,
        path: buffer.target().and_then(FileTarget::relative_path),
        outside: buffer
            .target()
            .filter(|target| target.contained().is_none())
            .map(FileTarget::as_path),
        modified: buffer.text().is_modified(),
        cursor,
        access,
        diagnostics,
        formatter,
    }
}

/// The workspace walk that completes the path argument of one command line.
///
/// The state records whether the open command line already asked for its walk,
/// so a later character of the same line asks for no second walk. A line that
/// holds no path argument asks for nothing, and a closed line returns to
/// [`CompletionWalk::Unasked`]. See `docs/files.md`.
enum CompletionWalk {
    /// The line asked for no walk, because it holds no path argument.
    Unasked,
    /// A host-owned line owns the walk and its facade request identity.
    HostQueued {
        session: u64,
        request: u64,
        line: String,
        work: PickerRequest,
    },
    /// A host-owned walk runs or has finished.
    HostTaken {
        session: u64,
        request: u64,
        line: String,
        files: Option<Vec<Candidate>>,
    },
    /// The line asked for the walk, and the request waits for the event loop.
    Queued(PickerRequest),
    /// The event loop took the request of the line.
    ///
    /// The files stay empty while the walk runs, and after a cancelled or timed
    /// out walk, so the completion then offers no path and the command line
    /// stays usable.
    Taken(Vec<Candidate>),
}

impl CompletionWalk {
    /// Returns the workspace files that the finished walk collected.
    fn files(&self) -> &[Candidate] {
        match self {
            Self::Unasked | Self::Queued(_) | Self::HostQueued { .. } => &[],
            Self::Taken(files) => files,
            Self::HostTaken { files, .. } => files.as_deref().unwrap_or(&[]),
        }
    }

    /// Takes the queued request and records that the line asked for its walk.
    ///
    /// The recorded state outlives the request, so the next character of the
    /// same line queues no second walk.
    fn take_request(&mut self) -> Option<PickerRequest> {
        match mem::replace(self, Self::Taken(Vec::new())) {
            Self::Queued(request) => Some(request),
            Self::HostQueued {
                session,
                request,
                line,
                work,
            } => {
                *self = Self::HostTaken {
                    session,
                    request,
                    line,
                    files: None,
                };
                Some(work)
            }
            // The line asked for no walk, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Taken(_) | Self::HostTaken { .. }) => {
                *self = unchanged;
                None
            }
        }
    }
}

/// The host probe that the `:diagnostics` command asked for.
///
/// The state records whether one probe already runs, so a second command starts
/// no second probe and the buffer opens once for each request. The probe reads
/// the executable search path, which is filesystem work, so the event loop
/// hands the request to the bounded worker service. See
/// `docs/architecture.md`.
enum HostProbe {
    /// No command asked for a host report.
    Unasked,
    /// One command asked for the report, and the request waits for the event
    /// loop.
    Queued {
        request: HostReportRequest,
        /// The window that asked, which shows the report.
        window: WindowId,
    },
    /// The event loop took the request, and the buffer opens when it answers.
    Running { window: WindowId },
}

impl HostProbe {
    /// Takes the queued request and records that the probe runs.
    ///
    /// The recorded state outlives the request, so a second command queues no
    /// second probe.
    fn take_request(&mut self) -> Option<HostReportRequest> {
        match mem::replace(self, Self::Unasked) {
            Self::Queued { request, window } => {
                *self = Self::Running { window };
                Some(request)
            }
            // No command asked for a report, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Running { .. }) => {
                *self = unchanged;
                None
            }
        }
    }
}

#[cfg(test)]
pub(super) fn test_root(path: PathBuf) -> Arc<WorktreeRoot> {
    Arc::new(WorktreeRoot::open(path).expect("the test workspace root exists"))
}

/// The gate that holds the tests which build one platform watcher.
///
/// One stream of the platform costs about half a second to build, and the
/// platform serializes those builds across the process. Two such tests of one
/// binary therefore wait for each other, and the second can pass the deadline
/// that its own wait states. The gate runs them one at a time, so a deadline
/// measures the watcher and not the load of the suite. `kvim-runtime` holds
/// the same gate for the same reason.
///
/// The gate is a Tokio mutex, because an asynchronous test holds it across an
/// await. It needs no recovery from a panic: a test that fails under the gate
/// releases it for the next one.
#[cfg(test)]
pub(super) static PLATFORM_WATCHER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The visible editor state of one terminal.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use ratatui::layout::Rect;
///
/// use kvim_settings::EditorSettings;
/// use kvim_terminal::{Key, KeyCode, TerminalEvent};
/// use kvim_tui::__private::{Redraw, Session};
///
/// let root = std::sync::Arc::new(
///     kvim_path::WorktreeRoot::open(
///         std::env::current_dir().expect("the process holds a working directory"),
///     )
///     .expect("the working directory is a worktree"),
/// );
/// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
/// let now = Duration::ZERO;
///
/// // `i` enters Insert mode, and a printable key inserts one character.
/// session.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('i'))), now);
/// let redraw = session.handle_event(
///     TerminalEvent::Key(Key::plain(KeyCode::Char('x'))),
///     now,
/// );
/// assert_eq!(redraw, Redraw::Needed);
/// // The buffer terminates its last line, so the text ends with a line ending.
/// assert_eq!(session.buffer().to_string(), "x\n");
/// ```
pub struct Session {
    /// The wait that the notice counts, while one runs.
    wait: Option<Wait>,
    /// The file that the running open or reload names.
    file_subject: String,
    /// The jobs that `Ctrl-C` gave up and the driver has not cancelled yet.
    stopped_work: Vec<StoppedWork>,
    /// The saves without a confirmed outcome when the editor ended.
    unconfirmed: Vec<UnconfirmedWrite>,
    /// The identity that every published event of this editor carries.
    instance: EditorInstanceId,
    /// What the host granted this editor.
    access: EditorAccess,
    /// The bounded facts that the host still has to read.
    events: EditorOutbox,
    /// What the running input reduction reports to the host.
    ///
    /// A focus boundary, a close request, and a refusal leave the editor with
    /// the answer of the input that produced them, so none of them needs a
    /// queue slot. See `docs/embedding.md`.
    outcome: ReductionOutcome,
    /// The outbox slot that the running save owns.
    ///
    /// The editor runs one file operation at a time, so one slot covers every
    /// save. The reservation exists before the write starts, so a completed
    /// write always owns the slot of its `FileWritten` fact.
    write_slot: Option<EventReservation>,
    /// The outbox slot that the running workspace mutation owns.
    mutation_slot: Option<EventReservation>,
    area: Rect,
    presentation: EditorPresentation,
    settings: EditorSettings,
    theme: Theme,
    root: Arc<WorktreeRoot>,
    /// The highlighter that every analysis job of this session shares.
    ///
    /// One analysis runs at a time, so one highlighter keeps the compiled query
    /// of each language that the session opened, and it releases every one of
    /// them with the session.
    highlighter: Arc<Mutex<SyntaxHighlighter>>,
    buffers: Buffers,
    active: BufferId,
    /// The loaded buffers in use order, which picks the buffer that follows an
    /// unload (D-001). Its size is bounded by the buffer list itself
    /// (`BUFFERS_MAX`), a structural bound and not a tunable limit.
    recent: RecentBuffers,
    /// The file operation that waits for the bounded worker service.
    file_outbox: Option<FileRequest>,
    /// The file operation that the editor waits for.
    file_pending: Option<PendingFile>,
    /// The user file operations that wait for the running one.
    ///
    /// A value exists only while something blocks it, because every end of a
    /// file operation and of a format calls [`Session::start_waiting`].
    waiting: Waiting,
    /// Reports whether a workspace change still needs its reload check.
    ///
    /// The editor runs one file operation at a time, so a burst that arrives
    /// during a save waits for that save instead of displacing it.
    reload_due: bool,
    /// The buffers whose unsaved changes `:q!` discarded and whose files the
    /// editor still has to read, each with the revision that the user discarded.
    /// The list holds one entry for each loaded buffer at most.
    discards: BTreeMap<BufferId, BufferRevision>,
    windows: Windows,
    /// The file-tree sidebar, its clipboard, and its workspace requests.
    tree: TreeSidebar,
    /// The sidebar region of the window tree, while the tree ever opened it.
    tree_region: Option<WindowId>,
    /// The host-owned sidebar viewport, after the host records its geometry.
    ///
    /// The value stays separate from `tree_region`, which remains the owner of
    /// standalone geometry. A host resize replaces this complete value.
    host_file_sidebar_viewport: Option<Viewport>,
    /// The picker that covers the terminal, while one is open.
    ///
    /// The picker owns its own prompt, so it lives exactly as long as that
    /// prompt. See `docs/files.md`.
    picker: Option<PickerState>,
    /// The review of one captured diff.
    ///
    /// The value survives a close, so a reader that jumps into a file and
    /// returns keeps every read mark and the cursor. See `docs/diff-view.md`.
    review: Option<ReviewSurface>,
    /// Reports whether the review owns the frame and the keys.
    review_open: bool,
    /// The diff captures that the bounded process service must run.
    diff_outbox: VecDeque<(ChangeSection, WorktreeDiffRequest)>,
    /// Reports whether the editor already named a refused diff capture.
    diff_reported: bool,
    /// Reports whether the editor already named the missing `rg` command.
    ///
    /// A missing command is a normal state, so the editor reports it once and
    /// stays usable.
    ripgrep_reported: bool,
    /// Reports whether the editor already named the missing `git` command.
    ///
    /// A missing command is a normal state, so the editor reports it once and
    /// stays usable without the repository state. See `docs/git.md`.
    git_reported: bool,
    /// Reports whether the editor already named the state of the watcher.
    ///
    /// A host that refuses the watch is a normal state, so the editor reports
    /// it once and stays usable with the manual refresh. The missing watcher
    /// and the workspace that carries a watch in part share this flag, so one
    /// session shows one watch report and a later burst adds no noise. See
    /// `docs/files.md`.
    watch_reported: bool,
    editing: EditingState,
    registers: Registers,
    /// The system clipboard boundary that the composition root selected.
    clipboard: SessionClipboard,
    /// The policy that the host granted for the system clipboard.
    clipboard_access: ClipboardAccess,
    /// The clipboard operation that runs now, and how far it progressed.
    clipboard_activity: ClipboardActivity,
    /// The input that waits behind a paste (D-017).
    hold: InputHold,
    /// The unnamed-register revision that the system clipboard already holds.
    ///
    /// The revision counts every register write, so one comparison covers every
    /// yank, delete, and change without a text comparison. See
    /// `docs/clipboard.md`.
    clipboard_revision: u64,
    resolver: Resolver,
    /// The language adapters of this build. Only an adapter selects a path.
    languages: LanguageRegistry,
    /// The analysis state of every buffer that a language adapter serves.
    analysis: BTreeMap<BufferId, BufferAnalysis>,
    /// The text that the analysis job which runs now describes.
    ///
    /// One job runs at a time, so a newer buffer version and a newer picker
    /// preview each replace the job that they supersede instead of adding a
    /// second one.
    analysis_pending: Option<AnalysisTarget>,
    recovery: Recovery,
    /// The injected directory of the persistent undo files and the recovery
    /// records. A session without it writes and reads neither.
    state_directory: Option<PathBuf>,
    /// The language-server requests, diagnostics, and per-buffer settings.
    ///
    /// The session never speaks the protocol. It builds bounded requests, and
    /// the event loop hands them to the language services. See
    /// `docs/language-services.md`.
    language: LanguageState,
    /// Optional settled-change emphasis over the active file.
    source_change_emphasis: Option<SourceChangeEmphasis>,
    /// Non-reusing identity of the newest emphasis request or invalidation.
    source_change_generation: SourceChangeGeneration,
    /// The newest completed asynchronous emphasis outcome.
    source_change_result: Option<Result<(), SourceChangeEmphasisRefusal>>,
    /// The optional generic source presentation over the active file.
    source_presentation: Option<SourcePresentation>,
    /// The newest completed asynchronous presentation outcome.
    source_presentation_result: Option<Result<(), SourcePresentationRefusal>>,
    search: Option<ActiveSearch>,
    prompt: Option<PromptLine>,
    /// The confirmation that waits for a named choice, while one is open.
    ///
    /// At most one question waits, so a second request opens none. See
    /// `docs/input-actions.md`.
    confirmation: Option<OpenQuestion>,
    /// The workspace walk that completes the path argument of `:e`.
    ///
    /// The command line asks for the walk when it first holds a path argument,
    /// so one open line asks for exactly one walk and most lines ask for none.
    /// The session walks no directory, so the event loop hands the request to
    /// the bounded worker service. The completion then filters the collected
    /// files while the user types. See `docs/files.md`.
    completion_walk: CompletionWalk,
    /// The value of one environment variable, for a typed path.
    variables: fn(&str) -> Option<OsString>,
    /// The home directory, for a `~` in a typed path.
    home_directory: Option<PathBuf>,
    file_reach: FileReach,
    /// Monotonic identity of the newest host-owned command line.
    host_command_session: u64,
    /// Whether the newest host-owned command line remains open.
    host_command_session_open: bool,
    /// The host probe that `:diagnostics` asked for.
    ///
    /// The session reads no executable search path, so the event loop hands the
    /// request to the bounded worker service and the buffer opens when the
    /// probe answers. See `docs/architecture.md`.
    host_probe: HostProbe,
    message: Option<Message>,
    /// The bounded history of every report that the editor made.
    ///
    /// The message line keeps one message, so a replaced message would be gone
    /// without this log. `:logs` opens one snapshot of it as a buffer. See
    /// `docs/windows.md`.
    log: EditorLog,
    /// The open floating overlay of the language services.
    float: Option<Float>,
    which_key: Option<Vec<WhichKeyRow>>,
    /// Whether this session derives and paints its private which-key overlay.
    embedded_which_key: bool,
    /// The progress of every language server and every mirrored message.
    notifications: NotificationBoard,
    /// The one viewport that a wheel event moved before `settle` runs.
    pointer_scrolled: Option<PointerScrollTarget>,
    /// The active buffer drag, or the legal idle state.
    pointer_drag: PointerDragState,
    /// The active border drag, or the legal idle state.
    border_drag: BorderDragState,
    /// The bounded physical click sequence used for sidebar activation.
    sidebar_click: SidebarClickState,
    /// The elapsed time that the event loop reported last.
    ///
    /// The session reads no clock. The loop passes the elapsed time into every
    /// entry point, and a report that carries no time of its own, such as a
    /// message, uses this value. See `docs/responsiveness.md`.
    clock: Duration,
    run: RunState,
}

impl Session {
    /// Creates a session that shows one empty scratch buffer.
    ///
    /// The workspace root is the capability and directory that the file tree
    /// shows. The caller resolves it once, because the session performs no
    /// filesystem work. See `docs/files.md`.
    ///
    /// # Panics
    ///
    /// Panics when the hardcoded first-release binding table is invalid. This
    /// is a cold-path bootstrap check, so an invalid table must fail at start.
    #[must_use]
    pub fn new(area: Rect, settings: EditorSettings, root: Arc<WorktreeRoot>) -> Self {
        Self::new_with_registry_and_presentation(
            area,
            settings,
            root,
            Registry::first_release(),
            EditorPresentation::default(),
        )
    }

    /// Creates a session with one caller-selected validated registry.
    #[doc(hidden)]
    #[must_use]
    pub fn new_with_registry(
        area: Rect,
        settings: EditorSettings,
        root: Arc<WorktreeRoot>,
        registry: Registry,
    ) -> Self {
        Self::new_with_registry_and_presentation(
            area,
            settings,
            root,
            registry,
            EditorPresentation::default(),
        )
    }

    /// Creates a session with one realized fixed presentation.
    #[doc(hidden)]
    #[must_use]
    pub fn new_with_registry_and_presentation(
        area: Rect,
        settings: EditorSettings,
        root: Arc<WorktreeRoot>,
        registry: Registry,
        presentation: EditorPresentation,
    ) -> Self {
        let (buffers, active) = Buffers::new(FileBuffer::scratch(&settings.files));
        let instance = EditorInstanceId::allocate();
        let mut session = Self {
            instance,
            access: EditorAccess::ReadWrite,
            events: EditorOutbox::new(instance),
            outcome: ReductionOutcome::Applied,
            write_slot: None,
            mutation_slot: None,
            area,
            presentation,
            settings,
            theme: Theme::new(),
            root: Arc::clone(&root),
            highlighter: Arc::new(Mutex::new(SyntaxHighlighter::new())),
            buffers,
            active,
            recent: {
                let mut recent = RecentBuffers::default();
                recent.touch(active);
                recent
            },
            file_outbox: None,
            file_pending: None,
            waiting: Waiting::default(),
            reload_due: false,
            discards: BTreeMap::new(),
            wait: None,
            file_subject: String::new(),
            stopped_work: Vec::new(),
            unconfirmed: Vec::new(),
            windows: Windows::new(
                active,
                shell_areas(area, presentation).body,
                settings.windows,
            ),
            tree: TreeSidebar::new(Arc::clone(&root)),
            tree_region: None,
            host_file_sidebar_viewport: None,
            picker: None,
            review: None,
            review_open: false,
            diff_outbox: VecDeque::new(),
            diff_reported: false,
            ripgrep_reported: false,
            git_reported: false,
            watch_reported: false,
            editing: EditingState::new(),
            registers: Registers::default(),
            clipboard: SessionClipboard::default(),
            clipboard_access: ClipboardAccess::None,
            clipboard_activity: ClipboardActivity::Idle,
            hold: InputHold::default(),
            clipboard_revision: 0,
            resolver: Resolver::new(registry, settings.input),
            languages: LanguageRegistry::first_release(),
            analysis: BTreeMap::new(),
            analysis_pending: None,
            recovery: Recovery::default(),
            state_directory: None,
            language: LanguageState::default(),
            source_change_emphasis: None,
            source_change_generation: SourceChangeGeneration::new(),
            source_change_result: None,
            source_presentation: None,
            source_presentation_result: None,
            search: None,
            prompt: None,
            confirmation: None,
            completion_walk: CompletionWalk::Unasked,
            variables: no_variable,
            home_directory: None,
            file_reach: FileReach::default(),
            host_command_session: 0,
            host_command_session_open: false,
            host_probe: HostProbe::Unasked,
            message: None,
            log: EditorLog::default(),
            float: None,
            which_key: None,
            embedded_which_key: presentation.which_key_embedded(),
            notifications: NotificationBoard::default(),
            pointer_scrolled: None,
            pointer_drag: PointerDragState::Idle,
            border_drag: BorderDragState::Idle,
            sidebar_click: SidebarClickState::Idle,
            clock: Duration::ZERO,
            run: RunState::Running,
        };
        session.reconcile_viewports(None);
        session
    }

    #[must_use]
    pub(super) fn with_state_directory(mut self, directory: PathBuf) -> Self {
        self.state_directory = Some(directory);
        self
    }

    /// Sets the lookup that a `$NAME` in a typed path reads.
    #[must_use]
    pub(super) fn with_variables(mut self, variables: fn(&str) -> Option<OsString>) -> Self {
        self.variables = variables;
        self
    }

    /// Names the home directory that the sidebar header shortens to `~`, and
    /// that a `~` in a typed path names.
    #[must_use]
    pub(super) fn with_home_directory(mut self, directory: PathBuf) -> Self {
        self.home_directory = Some(directory.clone());
        self.tree.set_home(directory);
        self
    }

    /// Grants what this editor may reach of the system clipboard.
    ///
    /// [`ClipboardAccess::System`] performs the platform selection once, here,
    /// because it reads the target platform and the executable search path. A
    /// session without this call keeps [`ClipboardAccess::None`] and reaches no
    /// clipboard command at all, which keeps every test free from the host
    /// clipboard. See `docs/clipboard.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{ClipboardAccess, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_clipboard(ClipboardAccess::System);
    /// assert_eq!(session.clipboard_access(), ClipboardAccess::System);
    /// ```
    #[must_use]
    pub fn with_clipboard(mut self, access: ClipboardAccess) -> Self {
        self.clipboard = access.realize();
        self.clipboard_access = access;
        self
    }

    /// Returns what this editor may reach of the system clipboard.
    #[inline]
    #[must_use]
    pub const fn clipboard_access(&self) -> ClipboardAccess {
        self.clipboard_access
    }

    /// Sets whether construction keeps the initial Git status request.
    ///
    /// This is an internal adapter seam for a facade that makes Git an
    /// explicit optional capability. The compatibility constructor keeps its
    /// existing enabled behavior.
    #[doc(hidden)]
    #[must_use]
    pub fn with_git_status(mut self, enabled: bool) -> Self {
        if !enabled {
            self.tree.disable_git_status();
        }
        self
    }

    /// Injects one explicit clipboard boundary.
    ///
    /// The tests of this crate drive the deferred boundary without a platform
    /// command, so no test reaches the host clipboard.
    #[cfg(test)]
    #[must_use]
    pub(super) fn with_session_clipboard(mut self, clipboard: SessionClipboard) -> Self {
        self.clipboard = clipboard;
        self
    }

    /// Grants the access that the host decided for this editor.
    ///
    /// [`EditorAccess::ViewOnly`] refuses every text change, every save, every
    /// format, and every workspace mutation. The default is
    /// [`EditorAccess::ReadWrite`], which keeps the standalone behavior. See
    /// `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorAccess, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_access(EditorAccess::ViewOnly);
    /// assert_eq!(session.access(), EditorAccess::ViewOnly);
    /// ```
    #[must_use]
    pub fn with_access(mut self, access: EditorAccess) -> Self {
        self.access = access;
        self
    }

    /// Selects whether this session derives and paints its private which-key overlay.
    #[doc(hidden)]
    #[must_use]
    pub fn with_embedded_which_key(mut self, embedded: bool) -> Self {
        self.embedded_which_key = embedded;
        if !embedded {
            self.which_key = None;
        }
        self
    }

    /// Returns the identity that every published event of this editor carries.
    #[must_use]
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }

    /// Returns what the host granted this editor.
    #[must_use]
    pub const fn access(&self) -> EditorAccess {
        self.access
    }

    /// Returns the cursor shape that the current mode asks for.
    ///
    /// The host owns the terminal, so it decides whether to apply the request.
    #[must_use]
    pub const fn cursor_shape(&self) -> CursorShape {
        cursor_shape(self.editing.mode())
    }

    /// Takes the next fact or request that the host must read.
    ///
    /// The mandatory facts of the durable operations leave first, then the
    /// active file, then the coalesced redraw request. See `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorEvent, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let reduction = session.apply_command(Command::SplitAdaptive, None, None, Duration::ZERO);
    /// assert_eq!(reduction.instance, session.instance());
    ///
    /// let published = session.take_event().expect("the split needs one frame");
    /// assert_eq!(published.instance, session.instance());
    /// assert_eq!(published.event, EditorEvent::RedrawRequested);
    /// ```
    #[must_use]
    pub fn take_event(&mut self) -> Option<PublishedEvent> {
        self.publish_pending_recovery_events();
        let event = self.events.take();
        self.publish_pending_recovery_events();
        event
    }

    /// Returns the terminal rectangle that the session renders into.
    #[must_use]
    pub const fn area(&self) -> Rect {
        self.area
    }

    /// Accepts one new rectangle for this editor.
    ///
    /// The layout, the viewports, and the cursor all follow the accepted
    /// rectangle, so a host changes the geometry with this call and renders
    /// into the same rectangle afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`GeometryError::Empty`] for a rectangle without a cell. The
    /// editor keeps the rectangle that it accepted before.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let area = Rect::new(4, 2, 40, 12);
    /// session.set_area(area).expect("the rectangle holds cells");
    /// assert_eq!(session.area(), area);
    /// assert!(session.set_area(Rect::new(4, 2, 0, 12)).is_err());
    /// ```
    pub fn set_area(&mut self, area: Rect) -> Result<Redraw, GeometryError> {
        if area.width == 0 || area.height == 0 {
            return Err(GeometryError::Empty { area });
        }
        let redraw = self.resize(area);
        self.reconcile_viewports(None);
        self.reconcile_tree();
        self.reconcile_picker();
        let redraw = redraw.or(self.reconcile_recovery_question());
        self.note_redraw(redraw);
        Ok(redraw)
    }

    /// Renders one frame into the supplied cells.
    ///
    /// The editor writes only inside `area` and returns the cursor that the
    /// frame asks for. The host decides whether to apply that request.
    ///
    /// # Errors
    ///
    /// Returns [`GeometryError::Empty`] for a rectangle without a cell,
    /// [`GeometryError::OutsideBuffer`] for a rectangle that leaves the cell
    /// buffer, and [`GeometryError::Unreconciled`] for a rectangle that the
    /// editor did not accept through [`Session::set_area`]. Every error leaves
    /// every cell of the buffer unchanged.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::buffer::Buffer;
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let area = Rect::new(2, 1, 40, 12);
    /// let mut session = Session::new(area, EditorSettings::default(), root);
    /// let mut cells = Buffer::empty(Rect::new(0, 0, 60, 20));
    /// let cursor = session.draw(&mut cells, area).expect("the rectangle fits");
    /// assert!(cursor.position.is_some());
    ///
    /// // A rectangle that leaves the buffer changes no cell.
    /// let before = cells.clone();
    /// assert!(session.draw(&mut cells, Rect::new(40, 1, 40, 12)).is_err());
    /// assert_eq!(cells, before);
    /// ```
    pub fn draw(
        &self,
        buffer: &mut CellBuffer,
        area: Rect,
    ) -> Result<CursorRequest, GeometryError> {
        if area.width == 0 || area.height == 0 {
            return Err(GeometryError::Empty { area });
        }
        if area != self.area {
            return Err(GeometryError::Unreconciled {
                area,
                accepted: self.area,
            });
        }
        if !fits(area, buffer.area) {
            return Err(GeometryError::OutsideBuffer {
                area,
                buffer: buffer.area,
            });
        }
        let position = super::render::draw(buffer, &self.visible());
        Ok(CursorRequest {
            position,
            shape: cursor_shape(self.editing.mode()),
        })
    }

    /// Opens one file of this worktree.
    ///
    /// The path is relative to the root that the host supplied, so the editor
    /// reaches no file outside that root. The open leaves the editor as one
    /// file request, because the editor reads no file itself. See
    /// `docs/embedding.md` and `docs/files.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_path::WorktreeRelativePath;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let path = WorktreeRelativePath::new("Cargo.toml").expect("the path is contained");
    /// let _ = session.open(path);
    ///
    /// // The host hands the request to its bounded worker service.
    /// let request = session.take_file_request().expect("the open needs one file read");
    /// session.apply_file_result(request.run());
    /// assert_eq!(session.buffers().len(), 2);
    /// ```
    #[must_use]
    pub fn open(&mut self, path: WorktreeRelativePath) -> Redraw {
        if self.holds_input() {
            return self.hold_input(HeldInput::Open(self.reached_path(path)));
        }
        let path = self.reached_path(path);
        self.open_now(path, None)
    }

    /// Opens one path in the focused window, without a wait behind a paste.
    ///
    /// Every caller inside the editor uses this, because its input already
    /// passed [`Session::holds_input`] or it answers background work.
    fn open_now(&mut self, path: FilePath, position: Option<PendingPosition>) -> Redraw {
        let window = self.windows.focused_window();
        self.start_open(
            path,
            OpenTarget::Window {
                window,
                position,
                typed: None,
            },
        )
    }

    /// Opens the standalone startup file beside the construction scratch.
    ///
    /// This internal seam removes that scratch after a successful load only if
    /// no text change reached it while the file was loading.
    #[doc(hidden)]
    #[must_use]
    pub fn open_initial(&mut self, path: WorktreeRelativePath) -> Redraw {
        let scratch = self.active;
        let pristine = self.buffers.len() == 1
            && self.active_buffer().name() == SCRATCH_BUFFER_NAME
            && self.active_buffer().path().is_none()
            && !self.active_buffer().is_modified();
        if !pristine {
            return self.open(path);
        }
        let revision = self.active_buffer().text().revision();
        let path = self.reached_path(path);
        self.start_open(path, OpenTarget::Startup { scratch, revision })
    }

    fn start_open(&mut self, path: FilePath, target: OpenTarget) -> Redraw {
        let display_path = path.absolute(&self.root);
        if let Some(id) = self.buffers.find_path(&display_path) {
            let redraw = match target {
                OpenTarget::Window {
                    window, position, ..
                } => self.show_loaded(window, id, position),
                OpenTarget::Startup { .. } => self.switch_to(id),
            };
            self.note_redraw(redraw);
            return redraw;
        }
        if self.file_pending.is_some() {
            return self.wait_blocking(BlockingFile::Open { path, target });
        }
        let pending = match target {
            OpenTarget::Window {
                window,
                position,
                typed,
            } => PendingFile::Open {
                window,
                position,
                typed,
            },
            OpenTarget::Startup { scratch, revision } => {
                PendingFile::InitialOpen { scratch, revision }
            }
        };
        let files = self.settings.files;
        let redraw = self.start_file_request(
            FileRequest::Open(OpenRequest {
                root: Arc::clone(&self.root),
                path,
                files,
                state_directory: self.state_directory.clone(),
                recovery: self.recovery_lookup(),
            }),
            pending,
        );
        self.note_redraw(redraw);
        redraw
    }

    /// Applies one resolved command.
    ///
    /// The host owns the key resolver, so the editor receives the command and
    /// its count instead of a key. See `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorAccess, Refusal, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_access(EditorAccess::ViewOnly);
    /// let reduction = session.apply_command(Command::DeleteLine, None, None, Duration::ZERO);
    /// assert_eq!(reduction.refusal(), Some(Refusal::ViewOnly));
    /// ```
    #[must_use]
    pub fn apply_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        now: Duration,
    ) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Command {
                command,
                count,
                register,
            });
        }
        self.read_message();
        // The command reaches a waiting operator exactly as a key does.
        let resolution = self.resolver.apply(command, count, register);
        let redraw = self.apply_resolution(resolution);
        self.finish_input(redraw, now)
    }

    /// Applies one host-owned resolver decision through kvim's grammar.
    #[doc(hidden)]
    #[must_use]
    pub fn apply_semantic_dispatch(
        &mut self,
        dispatch: kvim_input::Dispatch<Command>,
        now: Duration,
    ) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Dispatch(dispatch));
        }
        self.read_message();
        let resolution = self.resolver.dispatch(dispatch);
        let redraw = self.apply_resolution(resolution);
        self.finish_input(redraw, now)
    }

    /// Inserts one run of literal text.
    ///
    /// The host owns the text fallback of its focused scope, so it hands the
    /// literal characters to the editor. An open question and an open prompt
    /// line take them first. Insert mode is the only buffer mode that takes
    /// them.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// session.apply_command(Command::InsertBeforeCursor, None, None, Duration::ZERO);
    /// session.insert_literal("hi", Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "hi\n");
    /// ```
    #[must_use]
    pub fn insert_literal(&mut self, text: &str, now: Duration) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            // A held literal meets the bound of one paste block, so the queue
            // stays bounded in memory too.
            return match PasteText::new(text) {
                Ok(text) => self.hold_reduction(HeldInput::Literal(text)),
                Err(_) => self.finish_reduction(),
            };
        }
        self.read_message();
        let redraw = self.insert_owned_text(text);
        self.finish_input(redraw, now)
    }

    /// Applies one bounded paste as literal text.
    ///
    /// [`PasteText`] carries the bound, so no paste can exceed it. See
    /// `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::{Command, PasteText};
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// session.apply_command(Command::InsertBeforeCursor, None, None, Duration::ZERO);
    /// let block = PasteText::new("pasted").expect("the block is bounded");
    /// session.paste(&block, Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "pasted\n");
    /// ```
    #[must_use]
    pub fn paste(&mut self, text: &PasteText, now: Duration) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Paste(text.clone()));
        }
        self.read_message();
        let redraw = self.insert_owned_text(text.as_str());
        self.finish_input(redraw, now)
    }

    /// Returns the input context that this editor publishes.
    ///
    /// The host supplies this value to the shared resolver of its workspace,
    /// so the next resolution reads the current scope, the grammar phases, the
    /// text fallback, and the generation of this editor. See
    /// `docs/embedding.md`.
    #[must_use]
    pub fn input_context(&self) -> InputContextSnapshot<BindingScope> {
        self.resolver.snapshot()
    }

    /// Returns the focused context and optional resolver overlay scope.
    #[doc(hidden)]
    #[must_use]
    pub fn binding_context(&self) -> (InputContextSnapshot<BindingScope>, Option<BindingScope>) {
        let context = self.resolver.dispatch_context();
        (context.focus, context.overlay)
    }

    /// Cancels every pending semantic phase of this editor.
    ///
    /// A workspace composer proposes this effect before it moves focus or
    /// overlay ownership. The call closes an open question and an open prompt
    /// line, and it clears the count, the operator, the register, and the text
    /// object. The host then reads [`Session::input_context`] and resumes the
    /// proposed transition.
    #[must_use]
    pub fn cancel_pending(&mut self, now: Duration) -> Reduction {
        self.begin_input(now);
        let mut redraw = Redraw::Skipped;
        // The question owns the keys above the prompt, so it closes first and
        // the prompt below it closes next.
        match &self.confirmation {
            // A cancel is not the answer no, which lets a closing save close
            // its window. It drops the question and keeps the file.
            Some(OpenQuestion::Confirm(_)) if self.asks_about_result() => {
                self.confirmation = None;
                self.sync_context();
                redraw = self.start_waiting().or(Redraw::Needed);
            }
            Some(OpenQuestion::Confirm(_)) => {
                redraw = self.answer_confirmation(YesNo::No).or(redraw);
            }
            // The record stays undecided, so no decision is lost.
            Some(OpenQuestion::Recovery(_)) => {
                let later = QuestionInput::Answered(RecoveryDecision::Defer);
                redraw = self.answer_recovery(later).or(redraw);
            }
            None => {}
        }
        if self.prompt.is_some() {
            redraw = self.apply_prompt(PromptEdit::Cancel).or(redraw);
        }
        let _ = self.resolver.cancel();
        self.finish_input(redraw, now)
    }

    /// Starts one input reduction.
    fn begin_input(&mut self, now: Duration) {
        self.advance_clock(now);
        self.outcome = ReductionOutcome::Applied;
    }

    /// Settles the editor and reports what the input produced.
    fn finish_input(&mut self, redraw: Redraw, now: Duration) -> Reduction {
        let settled = self.settle(now).or(redraw);
        self.note_redraw(settled);
        self.finish_reduction()
    }

    /// Reports what the input produced.
    fn finish_reduction(&mut self) -> Reduction {
        Reduction {
            instance: self.instance,
            outcome: mem::replace(&mut self.outcome, ReductionOutcome::Applied),
        }
    }

    /// Holds one host input and answers that it applies.
    fn hold_reduction(&mut self, input: HeldInput) -> Reduction {
        let _ = self.hold_input(input);
        self.finish_reduction()
    }

    /// Latches the redraw request of one transition.
    fn note_redraw(&mut self, redraw: Redraw) {
        if redraw == Redraw::Needed {
            self.events.request_redraw();
        }
    }

    /// Refuses one durable change and reports the reason.
    ///
    /// The refusal reaches the host through the reduction and the message
    /// line, so no durable change ever fails without a report. See
    /// `docs/embedding.md`.
    fn refuse(&mut self, refusal: Refusal) -> Redraw {
        self.outcome = ReductionOutcome::Refused(refusal);
        self.set_message(refusal.note(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Records the one request that this input hands to the host.
    fn note_request(&mut self, request: InputRequest) {
        self.outcome = ReductionOutcome::Request(request);
    }

    /// Publishes the mandatory fact of one completed write.
    fn publish_write(&mut self, slot: Option<EventReservation>, path: FileLocation) {
        match slot {
            Some(slot) => self.events.commit(slot, EditorEvent::FileWritten { path }),
            None => debug_assert!(
                false,
                "every save reserves its slot before the write starts"
            ),
        }
    }

    /// Publishes the mandatory reconciliation request of one uncertain save.
    fn publish_save_reconciliation(&mut self, slot: Option<EventReservation>, path: FileLocation) {
        match slot {
            Some(slot) => self
                .events
                .commit(slot, EditorEvent::SaveReconciliationRequired { path }),
            None => debug_assert!(
                false,
                "every save reserves its slot before the write starts"
            ),
        }
    }

    /// Returns the slot of one operation that produced no durable change.
    fn release_slot(&mut self, slot: Option<EventReservation>) {
        if let Some(slot) = slot {
            self.events.release(slot);
        }
    }

    /// Ends this editor after its last window closed.
    ///
    /// The standalone loop reads [`Session::run_state`], and an embedding host
    /// reads the close request of the input that produced it. See
    /// `docs/embedding.md`.
    fn close_editor(&mut self) {
        self.close_editor_keeping(&BTreeSet::new());
        self.note_request(InputRequest::CloseRequested);
    }

    /// Ends this editor and keeps the recovery records of the named buffers.
    fn close_editor_keeping(&mut self, keep: &BTreeSet<BufferId>) {
        // A buffer that is still modified here loses its changes by request.
        for buffer in self.buffers.ids() {
            if !keep.contains(&buffer) {
                self.close_recovery(buffer);
            }
        }
        self.run = RunState::Finished;
    }

    /// Returns whether an open of this session takes a recovery record name.
    /// A view-only session takes no lock and writes nothing.
    const fn recovery_lookup(&self) -> RecoveryLookup {
        match self.access {
            EditorAccess::ReadWrite => RecoveryLookup::Claim,
            EditorAccess::ViewOnly => RecoveryLookup::Skip,
        }
    }

    /// Returns the text of the active buffer.
    #[must_use]
    pub fn buffer(&self) -> &TextBuffer {
        self.active_buffer().text()
    }

    /// Returns the active buffer.
    #[must_use]
    pub fn active_buffer(&self) -> &FileBuffer {
        self.buffers
            .get(self.active)
            .expect("the session always keeps the active buffer loaded")
    }

    /// Returns the loaded buffers.
    #[must_use]
    pub const fn buffers(&self) -> &Buffers {
        &self.buffers
    }

    /// Reports whether any loaded buffer has unsaved changes.
    #[doc(hidden)]
    #[must_use]
    pub fn has_modified_buffer(&self) -> bool {
        self.buffers.has_modified_buffer()
    }

    /// Returns the identity of the active buffer.
    #[must_use]
    pub const fn active(&self) -> BufferId {
        self.active
    }

    /// Returns semantic editor facts without formatting or I/O.
    #[doc(hidden)]
    #[must_use]
    pub fn status(&self) -> EditorStatus<'_> {
        editor_status(EditorStatusContext {
            active: self.active,
            buffers: &self.buffers,
            windows: &self.windows,
            mode: self.editing.mode(),
            settings: &self.settings,
            languages: self.languages,
            language: &self.language,
            instance: self.instance,
            access: self.access,
        })
    }

    fn source_area(&self, window: WindowId, area: Rect) -> (Rect, Option<Rect>) {
        source_area(
            area,
            window == self.windows.focused_region() && self.source_presentation_is_active(),
        )
    }

    fn source_presentation_is_active(&self) -> bool {
        let Some(presentation) = self.source_presentation.as_ref() else {
            return false;
        };
        self.active_buffer()
            .target()
            .is_some_and(|target| target.relative_path() == Some(presentation.path()))
    }

    pub(super) fn emphasize_source_change(
        &mut self,
        emphasis: SourceChangeEmphasis,
    ) -> Result<Redraw, SourceChangeEmphasisRefusal> {
        if self.run != RunState::Running {
            return Err(SourceChangeEmphasisRefusal::NoEditor);
        }
        let generation = self.source_change_generation.allocate()?;
        if self.file_pending.is_some() {
            return Err(SourceChangeEmphasisRefusal::Busy);
        }
        let requested = self.root.as_path().join(emphasis.path().as_path());
        let active = self.active_buffer();
        if active.path() == Some(requested.as_path()) {
            if active.is_modified() {
                return Err(SourceChangeEmphasisRefusal::DirtyBuffer);
            }
            let Some(target) = active.target().cloned() else {
                return Err(SourceChangeEmphasisRefusal::OpenFailed);
            };
            let buffer = self.active;
            let revision = active.text().revision();
            let bytes_max = active.text().bytes_max();
            let identity = active.identity();
            return Ok(self.start_file_request(
                FileRequest::Reload(ReloadRequest {
                    targets: vec![ReloadTarget {
                        buffer,
                        target: target.clone(),
                        bytes_max,
                        trigger: ReloadTrigger::Refresh(identity),
                    }],
                    files: self.settings.files,
                    state_directory: self.state_directory.clone(),
                }),
                PendingFile::SourceChangeReload {
                    target: PendingReload {
                        buffer,
                        target,
                        revision,
                        unsaved: UnsavedText::Keep,
                    },
                    emphasis,
                    generation,
                },
            ));
        }
        if active.is_modified() {
            return Err(SourceChangeEmphasisRefusal::DifferentDirtyBuffer);
        }
        let path = emphasis.path().clone();
        let files = self.settings.files;
        Ok(self.start_file_request(
            FileRequest::Open(OpenRequest {
                root: Arc::clone(&self.root),
                path: FilePath::Contained(path),
                files,
                state_directory: self.state_directory.clone(),
                recovery: self.recovery_lookup(),
            }),
            PendingFile::SourceChangeOpen {
                emphasis,
                generation,
            },
        ))
    }

    #[cfg(test)]
    pub(super) fn set_source_change_generation_for_test(&mut self, generation: u64) {
        self.source_change_generation.set_for_test(generation);
    }

    pub(super) fn source_change_emphasis(&self) -> Option<&SourceChangeEmphasis> {
        self.source_change_emphasis.as_ref()
    }

    pub(super) fn take_source_change_result(
        &mut self,
    ) -> Option<Result<(), SourceChangeEmphasisRefusal>> {
        self.source_change_result.take()
    }

    pub(super) fn clear_source_change_emphasis(&mut self) -> Redraw {
        self.source_change_generation.invalidate();
        let redraw = if self.source_change_emphasis.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        };
        self.note_redraw(redraw);
        redraw
    }

    fn install_source_change_emphasis(&mut self, emphasis: SourceChangeEmphasis) {
        let first = emphasis.ranges()[0].first_line();
        self.source_change_emphasis = Some(emphasis);
        self.place_cursor(first, 0);
        self.reconcile_viewports(None);
        self.note_redraw(Redraw::Needed);
    }

    pub(super) fn present_source(
        &mut self,
        presentation: SourcePresentation,
    ) -> Result<Redraw, SourcePresentationRefusal> {
        if self.run != RunState::Running {
            return Err(SourcePresentationRefusal::NoEditor);
        }
        let requested = self.root.as_path().join(presentation.path().as_path());
        let active = self.active_buffer();
        if active.path() == Some(requested.as_path()) {
            if !presentation.fits(active.text().line_count()) {
                return Err(SourcePresentationRefusal::RangeOutsideBuffer);
            }
            self.install_source_presentation(presentation);
            return Ok(Redraw::Needed);
        }
        if active.is_modified() {
            return Err(SourcePresentationRefusal::DifferentDirtyBuffer);
        }
        if let Some(id) = self.buffers.find_path(&requested) {
            let Some(file) = self.buffers.get(id) else {
                debug_assert!(false, "the path lookup returns a loaded buffer");
                return Err(SourcePresentationRefusal::NoEditor);
            };
            if !presentation.fits(file.text().line_count()) {
                return Err(SourcePresentationRefusal::RangeOutsideBuffer);
            }
            let redraw = self.switch_to(id);
            self.install_source_presentation(presentation);
            return Ok(redraw.or(Redraw::Needed));
        }
        if self.file_pending.is_some() {
            return Err(SourcePresentationRefusal::Busy);
        }
        let path = presentation.path().clone();
        let files = self.settings.files;
        let redraw = self.start_file_request(
            FileRequest::Open(OpenRequest {
                root: Arc::clone(&self.root),
                path: FilePath::Contained(path),
                files,
                state_directory: self.state_directory.clone(),
                recovery: self.recovery_lookup(),
            }),
            PendingFile::SourcePresentation(presentation),
        );
        Ok(redraw)
    }

    pub(super) fn next_source_annotation(&mut self) -> Result<Redraw, SourcePresentationRefusal> {
        if !self.source_presentation_is_active() {
            return Err(if self.source_presentation.is_some() {
                SourcePresentationRefusal::WrongFile
            } else {
                SourcePresentationRefusal::NoPresentation
            });
        }
        let Some(presentation) = self.source_presentation.as_mut() else {
            unreachable!("the active presentation check found presentation state");
        };
        presentation.select_next()?;
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
        Ok(Redraw::Needed)
    }

    pub(super) fn previous_source_annotation(
        &mut self,
    ) -> Result<Redraw, SourcePresentationRefusal> {
        if !self.source_presentation_is_active() {
            return Err(if self.source_presentation.is_some() {
                SourcePresentationRefusal::WrongFile
            } else {
                SourcePresentationRefusal::NoPresentation
            });
        }
        let Some(presentation) = self.source_presentation.as_mut() else {
            unreachable!("the active presentation check found presentation state");
        };
        presentation.select_previous()?;
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
        Ok(Redraw::Needed)
    }

    pub(super) fn clear_source_presentation(&mut self) -> Redraw {
        let redraw = if self.source_presentation.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        };
        self.note_redraw(redraw);
        redraw
    }

    pub(super) fn source_presentation(&self) -> Option<&SourcePresentation> {
        self.source_presentation.as_ref()
    }

    pub(super) fn take_source_presentation_result(
        &mut self,
    ) -> Option<Result<(), SourcePresentationRefusal>> {
        self.source_presentation_result.take()
    }

    fn install_source_presentation(&mut self, presentation: SourcePresentation) {
        self.source_presentation = Some(presentation);
        self.reconcile_viewports(None);
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
    }

    /// Scrolls the focused window until the selected annotation reads well.
    ///
    /// The cursor moves to the first annotated line first, so the reconciled
    /// viewport already holds the current source height. The reveal then scrolls
    /// to the offset that [`source_viewport_first_row`] returns, which keeps
    /// context rows above the range instead of leaving it on the last row. The
    /// cursor returns to the first annotated line afterwards, because a scroll
    /// keeps its own cursor inside the scroll margin. See `docs/windows.md`.
    fn reveal_source_selection(&mut self) {
        if !self.source_presentation_is_active() {
            return;
        }
        let Some((first, last)) = self.source_presentation.as_ref().map(|presentation| {
            let selected = presentation.selected();
            (selected.first_line(), selected.last_line())
        }) else {
            return;
        };

        self.place_cursor(first, 0);
        self.reconcile_viewports(None);

        let window = self.windows.focused_window();
        let Some(state) = self.windows.state(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        let viewport = state.viewport();
        let rows = usize::from(viewport.height_rows().get());
        let total_rows = self.buffer().line_count();
        let target = source_viewport_first_row(first, last, total_rows, rows);
        let current = viewport.first_line();

        let Some(file) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        *state = if target >= current {
            state.scrolled_down(
                file.text(),
                target - current,
                ColumnLimit::LastCharacter,
                &self.settings.display,
            )
        } else {
            state.scrolled_up(
                file.text(),
                current - target,
                ColumnLimit::LastCharacter,
                &self.settings.display,
            )
        };
        self.place_cursor(first, 0);
    }

    /// Returns the active editor mode.
    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.editing.mode()
    }

    /// Returns the window tree and its layout.
    #[must_use]
    pub const fn windows(&self) -> &Windows {
        &self.windows
    }

    /// Returns the workspace file tree that the sidebar shows.
    #[must_use]
    pub const fn file_tree(&self) -> &FileTree {
        self.tree.tree()
    }

    /// Returns the file-sidebar rows that one embedded host draws.
    ///
    /// The call copies loaded state alone and reads no directory. See
    /// `docs/embedding.md`.
    pub(super) fn file_rows(&self) -> Vec<FileRow> {
        self.tree.host_rows()
    }

    /// Returns the worktree root as the header of the file sidebar shows it.
    pub(super) fn file_root_label(&self) -> String {
        self.tree.root_label()
    }

    /// Applies one file-sidebar input of an embedded host.
    ///
    /// The reduction latches the redraw request, exactly as one editor command
    /// does, so the host reads one `RedrawRequested` fact instead of a second
    /// return value. An expansion queues one directory read, which the next
    /// dispatch hands to the worker service.
    pub(super) fn reduce_file_sidebar(&mut self, input: FileSidebarInput) -> FileSidebarOutcome {
        let outcome = self.tree.reduce_host(input);
        self.reconcile_tree();
        self.note_redraw(Redraw::Needed);
        outcome
    }

    /// Applies one clipboard operation for a host-owned file sidebar.
    pub(super) fn operate_file_sidebar_clipboard(
        &mut self,
        operation: FileSidebarClipboardOperation,
    ) -> FileSidebarClipboardOutcome {
        let outcome = match operation {
            FileSidebarClipboardOperation::Copy => self
                .tree
                .hold(TransferMode::Copy)
                .map(|_| ())
                .map_err(file_sidebar_hold_refusal),
            FileSidebarClipboardOperation::Cut => self
                .tree
                .hold(TransferMode::Move)
                .map(|_| ())
                .map_err(file_sidebar_hold_refusal),
            FileSidebarClipboardOperation::Paste => self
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
    pub(super) fn operate_file_sidebar(
        &mut self,
        operation: FileSidebarOperation,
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
                self.host_file_sidebar_viewport = Some(Viewport::new(height_rows, width_cells));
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

    /// Returns the last message, or `None` while the line is empty.
    #[must_use]
    pub fn message(&self) -> Option<&Message> {
        self.message.as_ref()
    }

    /// Reports whether the editor keeps reading terminal events.
    #[must_use]
    pub const fn run_state(&self) -> RunState {
        self.run
    }

    /// Returns the elapsed time of the next state change that no event causes.
    ///
    /// Two changes reach this path. The which-key overlay appears after its
    /// delay, and a pending sequence holds no deadline and waits for the next
    /// key. The notification overlay advances its spinner and removes a
    /// finished item after its lifetime. The event loop therefore waits for a
    /// terminal event or for the earlier of these two times, never for a frame
    /// interval. See `docs/responsiveness.md`.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        let overlay = self
            .embedded_which_key
            .then(|| self.resolver.overlay_deadline())
            .flatten()
            .filter(|_| self.which_key.is_none());
        let notifications = self
            .notifications
            .next_deadline(self.settings.notifications);
        [overlay, notifications, self.wait_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Records the elapsed time that the event loop reported.
    ///
    /// The loop calls this before it applies a background result, because such
    /// a result carries no time of its own and may report a message that the
    /// notification overlay must expire later. See `docs/responsiveness.md`.
    pub fn advance_clock(&mut self, now: Duration) {
        self.clock = self.clock.max(now);
    }

    #[cfg(test)]
    pub(super) const fn clock(&self) -> Duration {
        self.clock
    }

    /// Applies one normalized terminal event.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_terminal::{Key, KeyCode, PasteText, TerminalEvent};
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    ///
    /// let insert = TerminalEvent::Key(Key::plain(KeyCode::Char('i')));
    /// let _ = session.handle_event(insert, Duration::ZERO);
    /// let block =
    ///     TerminalEvent::Paste(PasteText::new("two words").expect("the block is bounded"));
    /// let _ = session.handle_event(block, Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "two words\n");
    /// ```
    pub fn handle_event(&mut self, event: TerminalEvent, now: Duration) -> Redraw {
        self.begin_input(now);
        // `Ctrl-C` acts at once and never waits behind held input (D-023).
        let stops =
            matches!(&event, TerminalEvent::Key(key) if *key == Key::ctrl(KeyCode::Char('c')));
        if stops && let Some(redraw) = self.stop_waiting_work() {
            let settled = self.settle(now).or(redraw);
            self.note_redraw(settled);
            return settled;
        }
        // Input that acts on text or focus keeps its order behind a waiting
        // paste. A resize and a pointer motion change neither.
        let ordered = match &event {
            TerminalEvent::Resize { .. } => false,
            TerminalEvent::Key(_) if stops => false,
            TerminalEvent::Pointer(pointer) => pointer.action() != PointerAction::Motion,
            TerminalEvent::Key(_) | TerminalEvent::Paste(_) | TerminalEvent::Unsupported => true,
        };
        if ordered && self.holds_input() {
            return self.hold_input(HeldInput::Event(event));
        }
        if matches!(event, TerminalEvent::Key(_) | TerminalEvent::Paste(_)) {
            self.read_message();
        }
        let cancels_drag = match &event {
            TerminalEvent::Key(_)
            | TerminalEvent::Paste(_)
            | TerminalEvent::Resize { .. }
            | TerminalEvent::Unsupported => true,
            // A wheel scrolls the window and keeps the drag; the anchor is a
            // character position, so it survives the scroll.
            TerminalEvent::Pointer(_) => false,
        };
        if cancels_drag {
            self.pointer_drag = PointerDragState::Idle;
            self.border_drag = BorderDragState::Idle;
        }
        let preserves_sidebar_click = matches!(
            &event,
            TerminalEvent::Pointer(pointer)
                if matches!(
                    pointer.action(),
                    PointerAction::Press(PointerButton::Left)
                        | PointerAction::Release(PointerButton::Left)
                        | PointerAction::Motion
                )
        );
        if !preserves_sidebar_click {
            self.sidebar_click = SidebarClickState::Idle;
        }
        let redraw = match event {
            TerminalEvent::Key(key) => self.handle_key(key, now),
            // One paste block is one input, so it becomes one edit transaction
            // and one undo unit. A float is decoration of one answer, so the
            // paste closes it exactly as a key does.
            TerminalEvent::Paste(text) => {
                if self.confirmation.is_some() {
                    Redraw::Skipped
                } else {
                    let closed = self.close_float();
                    self.insert_owned_text(text.as_str()).or(closed)
                }
            }
            TerminalEvent::Resize { columns, rows } => self.resize(Rect::new(0, 0, columns, rows)),
            TerminalEvent::Pointer(pointer) => {
                // kvim binds no pointer motion target, so a press, a drag, and
                // a wheel abort a waiting operator.
                if !matches!(
                    pointer.action(),
                    PointerAction::Motion | PointerAction::Release(_)
                ) {
                    self.resolver.abort_operator();
                }
                self.handle_pointer(pointer, self.clock)
            }
            // Input that no binding accepts resets every pending grammar phase,
            // so a rejected chord never runs the binding of its unmodified key.
            TerminalEvent::Unsupported => {
                if self.confirmation.is_some() {
                    Redraw::Skipped
                } else {
                    let resolution = self.resolver.unsupported();
                    self.apply_resolution(resolution)
                }
            }
        };
        let settled = self.settle(now).or(redraw);
        self.note_redraw(settled);
        settled
    }

    /// Applies the state changes that the elapsed time alone causes.
    ///
    /// The which-key overlay and the notification overlay reach this path,
    /// because the pending sequence itself never expires.
    pub fn tick(&mut self, now: Duration) -> Redraw {
        self.begin_input(now);
        let settled = self.settle(now);
        self.note_redraw(settled);
        settled
    }

    /// Renders one frame of the visible state.
    ///
    /// The call changes no state, so a caller may render the same session
    /// twice and receive the same frame.
    pub fn render(&self, frame: &mut Frame<'_>) {
        super::render::frame(frame, &self.visible());
    }

    /// Returns the borrowed state that one frame reads.
    pub(super) fn visible(&self) -> Visible<'_> {
        Visible {
            instance: self.instance,
            access: self.access,
            area: self.area,
            presentation: self.presentation,
            theme: self.theme,
            settings: &self.settings,
            windows: &self.windows,
            tree: &self.tree,
            picker: self.picker.as_ref(),
            review: self.review.as_ref().filter(|_| self.review_open),
            buffers: &self.buffers,
            active: self.active,
            analysis: &self.analysis,
            languages: self.languages,
            language: &self.language,
            source_change_emphasis: self.source_change_emphasis.as_ref(),
            source_presentation: self.source_presentation.as_ref(),
            editing: &self.editing,
            search: self.search.as_ref(),
            prompt: self.prompt.as_ref(),
            confirmation: self.confirmation.as_ref(),
            message: self.message.as_ref(),
            float: self.float.as_ref(),
            which_key: self.which_key.as_deref().map(|rows| WhichKeyView {
                rows,
                pending: self.resolver.pending_keys(),
            }),
            notifications: &self.notifications,
        }
    }

    /// Restores every derived value after one transition.
    ///
    /// The overlay rows, the search matches, and the viewports all follow the
    /// state that the transition produced, so the next frame is consistent.
    fn settle(&mut self, now: Duration) -> Redraw {
        self.refresh_search();
        let target = self.pointer_scrolled.take();
        self.reconcile_viewports(match target {
            Some(PointerScrollTarget::Window(window)) => Some(window),
            _ => None,
        });
        if target != Some(PointerScrollTarget::Tree) {
            self.reconcile_tree();
        }
        if target != Some(PointerScrollTarget::Picker) {
            self.reconcile_picker();
        }
        if target != Some(PointerScrollTarget::Completion) {
            self.reconcile_completion();
        }
        let mirrored = self.reconcile_clipboard().or(self.refresh_wait());
        let advanced = self.notifications.advance(now, self.settings.notifications);
        let mirrored = mirrored.or(self.reconcile_recovery_question());
        let rows = self
            .embedded_which_key
            .then(|| self.resolver.which_key(now))
            .flatten();
        if rows.as_deref() == self.which_key.as_deref() {
            return mirrored.or(advanced);
        }
        self.which_key = rows;
        Redraw::Needed
    }

    /// Recomputes the layout for a new terminal size.
    fn resize(&mut self, area: Rect) -> Redraw {
        if area == self.area {
            return Redraw::Skipped;
        }
        self.area = area;
        // No key answers a question before a frame of the new size shows it.
        if let Some(question) = &self.confirmation {
            question.invalidate();
        }
        self.windows
            .set_terminal(shell_areas(area, self.presentation).body);
        if let Some(review) = self.review.as_mut() {
            review.set_height_rows(review_body_rows(area, self.presentation));
        }
        Redraw::Needed
    }

    fn handle_pointer(&mut self, pointer: PointerEvent, now: Duration) -> Redraw {
        if self.confirmation.is_some() {
            return self.drive_confirmation_pointer(dialog_pointer_event(pointer));
        }
        match pointer.action() {
            PointerAction::Wheel(wheel) => self.handle_pointer_wheel(pointer, wheel),
            PointerAction::Press(PointerButton::Left) => self.handle_pointer_click(pointer, now),
            PointerAction::Drag(PointerButton::Left) => self.handle_pointer_drag(pointer),
            PointerAction::Release(PointerButton::Left) => {
                self.pointer_drag = PointerDragState::Idle;
                self.border_drag = BorderDragState::Idle;
                let position = pointer.position();
                self.sidebar_click =
                    match std::mem::replace(&mut self.sidebar_click, SidebarClickState::Idle) {
                        SidebarClickState::AwaitingRelease(click)
                            if click.position == position
                                && self.tree.selected_entry_path().as_ref()
                                    == Some(&click.path) =>
                        {
                            SidebarClickState::AwaitingSecondPress(click)
                        }
                        SidebarClickState::Idle
                        | SidebarClickState::AwaitingRelease(_)
                        | SidebarClickState::AwaitingSecondPress(_) => SidebarClickState::Idle,
                    };
                Redraw::Skipped
            }
            PointerAction::Press(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Release(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Drag(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Motion => {
                self.pointer_drag = PointerDragState::Idle;
                self.border_drag = BorderDragState::Idle;
                Redraw::Skipped
            }
        }
    }

    fn handle_pointer_wheel(&mut self, pointer: PointerEvent, wheel: PointerWheel) -> Redraw {
        let rows =
            u32::from(self.settings.mouse.scroll_rows).saturating_mul(u32::from(wheel.ticks()));
        let down = match wheel.direction() {
            PointerWheelDirection::Down => true,
            PointerWheelDirection::Up => false,
            PointerWheelDirection::Left | PointerWheelDirection::Right => return Redraw::Skipped,
        };
        let cell = Cell::new(pointer.position().column(), pointer.position().row());
        if let Some(picker) = self.picker.as_mut() {
            let areas = picker_areas(self.area);
            if contains_cell(areas.results, cell) {
                picker.scroll(rows, down, usize::from(areas.results.height));
                self.pointer_scrolled = Some(PointerScrollTarget::Picker);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }
        if let Some(layout) = self.completion_layout()
            && contains_cell(layout.area, cell)
        {
            let Some(prompt) = self.prompt.as_mut() else {
                debug_assert!(false, "the completion layout belongs to an open prompt");
                return Redraw::Skipped;
            };
            let Some(completion) = prompt.completion.as_ref() else {
                debug_assert!(false, "the completion layout belongs to an open completion");
                return Redraw::Skipped;
            };
            prompt
                .completion_viewport
                .set_height_rows(u16::try_from(layout.shown).unwrap_or(u16::MAX));
            prompt.completion_viewport.scroll(
                completion
                    .candidates()
                    .iter()
                    .map(|_| ListItem::new(NonZeroU16::MIN)),
                rows,
                down,
            );
            self.pointer_scrolled = Some(PointerScrollTarget::Completion);
            return Redraw::Needed;
        }
        let overlays = self.pointer_overlays();
        let surfaces: Vec<_> = self
            .windows
            .layout()
            .regions()
            .iter()
            .map(|region| kvim_ui::SurfacePlacement {
                region: region.id,
                kind: region.kind,
                area: region.area,
                surface: (),
            })
            .collect();
        match hit_test(&surfaces, &overlays, cell) {
            HitTarget::Overlay(()) | HitTarget::Chrome => Redraw::Skipped,
            HitTarget::Sidebar(sidebar) => {
                if Some(sidebar) != self.tree_region {
                    return Redraw::Skipped;
                }
                self.tree.scroll(rows, down);
                self.pointer_scrolled = Some(PointerScrollTarget::Tree);
                Redraw::Needed
            }
            HitTarget::Surface(window) => {
                let Some(buffer) = self.windows.buffer(window) else {
                    return Redraw::Skipped;
                };
                let limit = self.scroll_limit(window);
                let Some(file) = self.buffers.get(buffer) else {
                    return Redraw::Skipped;
                };
                let Some(state) = self.windows.state_mut(window) else {
                    return Redraw::Skipped;
                };
                *state = if down {
                    state.scrolled_down(file.text(), rows as usize, limit, &self.settings.display)
                } else {
                    state.scrolled_up(file.text(), rows as usize, limit, &self.settings.display)
                };
                self.pointer_scrolled = Some(PointerScrollTarget::Window(window));
                if window == self.windows.focused_window() {
                    self.settle_pointer_move();
                }
                Redraw::Needed
            }
        }
    }

    /// Returns the column limit of a scroll in one window.
    ///
    /// Only the focused window is in the active mode, so a scroll in Insert mode
    /// keeps the cursor behind the last character there.
    fn scroll_limit(&self, window: WindowId) -> ColumnLimit {
        if window == self.windows.focused_window() {
            self.editing.column_limit()
        } else {
            ColumnLimit::LastCharacter
        }
    }

    /// Holds the borders under one pressed cell, if the cell names any.
    ///
    /// A press can land where a vertical and a horizontal border cross, so the
    /// capture keeps both and waits for the first movement to select one. The
    /// return value reports whether the press belongs to a border at all.
    fn begin_border_drag(&mut self, position: CellPosition) -> bool {
        let cell = Cell::new(position.column(), position.row());
        let mut vertical = None;
        let mut horizontal = None;
        for border in self.windows.layout().borders() {
            if !contains_cell(border.area(), cell) {
                continue;
            }
            match border.orientation() {
                Orientation::Vertical => vertical = Some(border.id()),
                Orientation::Horizontal => horizontal = Some(border.id()),
            }
        }
        if vertical.is_none() && horizontal.is_none() {
            return false;
        }
        self.border_drag = BorderDragState::Pending {
            vertical,
            horizontal,
            at: position,
        };
        true
    }

    /// Moves the captured border to the cell that the pointer reports.
    ///
    /// The delta is the movement along the axis of the border since the last
    /// reported cell, so the border follows the pointer without drift. A border
    /// that the layout no longer publishes ends the capture.
    fn handle_border_drag(&mut self, position: CellPosition) -> Redraw {
        let (border, at) = match self.border_drag {
            BorderDragState::Idle => return Redraw::Skipped,
            BorderDragState::Capturing { border, at } => (border, at),
            BorderDragState::Pending {
                vertical,
                horizontal,
                at,
            } => {
                let columns = i32::from(position.column()) - i32::from(at.column());
                let rows = i32::from(position.row()) - i32::from(at.row());
                if columns == 0 && rows == 0 {
                    return Redraw::Skipped;
                }
                // The dominant axis of the first movement selects the border. A
                // vertical border moves across columns, so it answers a
                // movement along that axis.
                let chosen = if columns.abs() >= rows.abs() {
                    vertical.or(horizontal)
                } else {
                    horizontal.or(vertical)
                };
                let Some(border) = chosen else {
                    self.border_drag = BorderDragState::Idle;
                    return Redraw::Skipped;
                };
                (border, at)
            }
        };
        let Some(placement) = self.windows.layout().border(border) else {
            self.border_drag = BorderDragState::Idle;
            return Redraw::Skipped;
        };
        let delta = match placement.orientation() {
            Orientation::Vertical => i32::from(position.column()) - i32::from(at.column()),
            Orientation::Horizontal => i32::from(position.row()) - i32::from(at.row()),
        };
        self.border_drag = BorderDragState::Capturing {
            border,
            at: position,
        };
        if delta == 0 {
            return Redraw::Skipped;
        }
        // The window views follow the new rectangles inside `resize_border`. A
        // border move changes no focus, so no other state follows it.
        match self.windows.resize_border(border, delta) {
            LayoutChange::Changed => Redraw::Needed,
            LayoutChange::Unchanged => Redraw::Skipped,
        }
    }

    fn handle_pointer_click(&mut self, pointer: PointerEvent, now: Duration) -> Redraw {
        self.pointer_drag = PointerDragState::Idle;
        let previous_sidebar_click =
            std::mem::replace(&mut self.sidebar_click, SidebarClickState::Idle);
        let cell = Cell::new(pointer.position().column(), pointer.position().row());
        if let Some(picker) = self.picker.as_mut() {
            let area = picker_areas(self.area).results;
            if contains_cell(area, cell) {
                let row = picker
                    .first_row()
                    .saturating_add(usize::from(cell.row().saturating_sub(area.y)));
                if !picker.select_row(row) {
                    return Redraw::Skipped;
                }
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }
        if let Some(layout) = self.completion_layout()
            && contains_cell(layout.area, cell)
        {
            let offset = usize::from(cell.row().saturating_sub(layout.area.y));
            if offset < layout.shown {
                let Some(prompt) = self.prompt.as_mut() else {
                    debug_assert!(false, "the completion layout belongs to an open prompt");
                    return Redraw::Skipped;
                };
                let Some(completion) = prompt.completion.as_mut() else {
                    debug_assert!(false, "the completion layout belongs to an open completion");
                    return Redraw::Skipped;
                };
                let row = layout.first.saturating_add(offset);
                if !completion.select_row(row) {
                    return Redraw::Skipped;
                }
                let selected = completion.selected().to_owned();
                let _ = prompt.line.write(selected);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }

        let overlays = self.pointer_overlays();
        let surfaces: Vec<_> = self
            .windows
            .layout()
            .regions()
            .iter()
            .map(|region| kvim_ui::SurfacePlacement {
                region: region.id,
                kind: region.kind,
                area: region.area,
                surface: (),
            })
            .collect();
        let target = hit_test(&surfaces, &overlays, cell);
        // A border lies inside a published region, so it takes the press before
        // that region. An interactive overlay still outranks it.
        if !matches!(target, HitTarget::Overlay(())) && self.begin_border_drag(pointer.position()) {
            return Redraw::Skipped;
        }
        match target {
            HitTarget::Overlay(()) | HitTarget::Chrome => Redraw::Skipped,
            HitTarget::Sidebar(sidebar) => {
                if Some(sidebar) != self.tree_region {
                    return Redraw::Skipped;
                }
                let Some(area) = self.windows.layout().area(sidebar) else {
                    return Redraw::Skipped;
                };
                let Some(geometry) = tree_body_geometry(area, &self.settings.display) else {
                    return Redraw::Skipped;
                };
                // The title row and the reserved scrollbar column carry no
                // entry, so a press on either one selects nothing.
                if !contains_cell(geometry.content, cell) {
                    return Redraw::Skipped;
                }
                let body_row = cell.row().saturating_sub(geometry.content.y);
                let row = usize::try_from(self.tree.view().first_line())
                    .unwrap_or(usize::MAX)
                    .saturating_add(usize::from(body_row));
                if !self.tree.select_row(row) {
                    return Redraw::Skipped;
                }
                let Some(path) = self.tree.selected_entry_path() else {
                    debug_assert!(false, "a selected tree row names one selectable path");
                    return Redraw::Skipped;
                };
                let focus_changed = self.windows.focused_region() != sidebar;
                self.windows.focus_region(sidebar);
                if focus_changed {
                    self.resolver.reset();
                    self.sync_context();
                }
                let double = match previous_sidebar_click {
                    SidebarClickState::AwaitingSecondPress(click) => {
                        click.path == path
                            && now >= click.at
                            && now - click.at <= self.settings.mouse.double_click_interval
                    }
                    SidebarClickState::Idle | SidebarClickState::AwaitingRelease(_) => false,
                };
                self.sidebar_click = if double {
                    SidebarClickState::Idle
                } else {
                    SidebarClickState::AwaitingRelease(SidebarClick {
                        path,
                        at: now,
                        position: pointer.position(),
                    })
                };
                if double {
                    self.open_selected_entry()
                } else {
                    Redraw::Needed
                }
            }
            HitTarget::Surface(window) => {
                let Some(area) = self.windows.layout().area(window) else {
                    return Redraw::Skipped;
                };
                let Some(buffer) = self.windows.buffer(window) else {
                    return Redraw::Skipped;
                };
                let (source_area, _) = self.source_area(window, area);
                let text_press = {
                    let Some(file) = self.buffers.get(buffer) else {
                        return Redraw::Skipped;
                    };
                    let geometry =
                        text_surface_geometry(source_area, file.text(), &self.settings.display);
                    geometry.is_text_column(pointer.position().column())
                };
                let (line, column) = {
                    let Some(file) = self.buffers.get(buffer) else {
                        return Redraw::Skipped;
                    };
                    let Some(state) = self.windows.state(window) else {
                        return Redraw::Skipped;
                    };
                    let Some(position) = source_at_cell(
                        file.text(),
                        source_area,
                        &self.settings.display,
                        usize::from(self.settings.indent.tab_width.get()),
                        state.first_line(),
                        state.left_column(),
                        pointer.position(),
                    ) else {
                        return Redraw::Skipped;
                    };
                    (
                        file.text().char_to_line(position).get(),
                        file.text().char_to_column(position).get(),
                    )
                };
                let focus_changed = self.windows.focused_region() != window;
                self.windows.focus_region(window);
                self.follow_focused_window();
                let Some(file) = self.buffers.get(buffer) else {
                    return Redraw::Skipped;
                };
                let Some(state) = self.windows.state_mut(window) else {
                    return Redraw::Skipped;
                };
                if matches!(
                    self.editing.mode(),
                    Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                ) {
                    self.editing.enter_mode(file.text(), state, Mode::Normal);
                }
                self.editing.move_to(file.text(), state, line, column);
                if text_press {
                    let anchor = state.cursor().position(file.text());
                    self.pointer_drag = PointerDragState::Dragging {
                        window,
                        buffer,
                        anchor,
                    };
                }
                self.settle_pointer_move();
                if focus_changed {
                    self.resolver.reset();
                }
                self.sync_context();
                self.sidebar_click = SidebarClickState::Idle;
                Redraw::Needed
            }
        }
    }

    fn handle_pointer_drag(&mut self, pointer: PointerEvent) -> Redraw {
        // A border capture owns every drag until the button goes up, so the
        // buffer under the pointer keeps its selection.
        if self.border_drag != BorderDragState::Idle {
            if self.picker.is_some() || self.completion_layout().is_some() {
                self.border_drag = BorderDragState::Idle;
                return Redraw::Skipped;
            }
            return self.handle_border_drag(pointer.position());
        }
        let PointerDragState::Dragging {
            window,
            buffer,
            anchor,
        } = self.pointer_drag
        else {
            return Redraw::Skipped;
        };
        if self.picker.is_some() || self.completion_layout().is_some() {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        }
        let Some(area) = self.windows.layout().area(window) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        if self.windows.buffer(window) != Some(buffer)
            || !self
                .windows
                .layout()
                .regions()
                .iter()
                .any(|region| region.id == window && region.kind == RegionKind::Surface)
        {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        }
        let (source_area, panel) = self.source_area(window, area);
        if panel.is_some_and(|panel| {
            contains_cell(
                panel,
                Cell::new(pointer.position().column(), pointer.position().row()),
            )
        }) {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        }
        let Some(file) = self.buffers.get(buffer) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        let geometry = text_surface_geometry(source_area, file.text(), &self.settings.display);
        let text_top = geometry.content.y;
        let text_bottom = geometry.content.bottom();
        if geometry.content.is_empty() {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        }
        let scroll_down = pointer.position().row() >= text_bottom;
        let scroll_up = pointer.position().row() < text_top;
        if scroll_up || scroll_down {
            let limit = self.scroll_limit(window);
            let Some(file) = self.buffers.get(buffer) else {
                self.pointer_drag = PointerDragState::Idle;
                return Redraw::Skipped;
            };
            let Some(state) = self.windows.state_mut(window) else {
                self.pointer_drag = PointerDragState::Idle;
                return Redraw::Skipped;
            };
            let rows = usize::from(self.settings.mouse.scroll_rows);
            *state = if scroll_down {
                state.scrolled_down(file.text(), rows, limit, &self.settings.display)
            } else {
                state.scrolled_up(file.text(), rows, limit, &self.settings.display)
            };
            self.pointer_scrolled = Some(PointerScrollTarget::Window(window));
            if window == self.windows.focused_window() {
                self.settle_pointer_move();
            }
        }
        let Some(file) = self.buffers.get(buffer) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        let gutter = geometry.gutter;
        let text_left = geometry
            .content
            .x
            .saturating_add(gutter)
            .min(geometry.content.right().saturating_sub(1));
        let column = pointer
            .position()
            .column()
            .clamp(text_left, geometry.content.right().saturating_sub(1));
        let row = pointer
            .position()
            .row()
            .clamp(text_top, text_bottom.saturating_sub(1));
        let cell = CellPosition::new(column, row);
        let Some(state) = self.windows.state(window) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        let Some(head) = source_at_cell(
            file.text(),
            source_area,
            &self.settings.display,
            usize::from(self.settings.indent.tab_width.get()),
            state.first_line(),
            state.left_column(),
            cell,
        ) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        let anchor_line = file.text().char_to_line(anchor).get();
        let anchor_column = file.text().char_to_column(anchor).get();
        let head_line = file.text().char_to_line(head).get();
        let head_column = file.text().char_to_column(head).get();
        let Some(state) = self.windows.state_mut(window) else {
            self.pointer_drag = PointerDragState::Idle;
            return Redraw::Skipped;
        };
        self.editing
            .move_to(file.text(), state, anchor_line, anchor_column);
        self.editing.enter_mode(file.text(), state, Mode::Normal);
        self.editing.enter_mode(file.text(), state, Mode::Visual);
        self.editing
            .move_to(file.text(), state, head_line, head_column);
        self.sync_context();
        Redraw::Needed
    }

    fn completion_layout(&self) -> Option<super::completion::CompletionMenuLayout> {
        let prompt = self.prompt.as_ref()?;
        let completion = prompt.completion.as_ref()?;
        completion_menu_layout(
            shell_areas(self.area, self.presentation).above_command_line(),
            completion,
            Some(&prompt.completion_viewport),
        )
    }

    fn pointer_overlays(&self) -> Vec<PointerOverlay<()>> {
        self.completion_layout()
            .map(|layout| PointerOverlay {
                id: (),
                area: layout.area,
                input: OverlayInput::Interactive,
            })
            .into_iter()
            .collect()
    }

    /// Resolves one key and applies the command, the prompt edit, or the text.
    fn handle_key(&mut self, key: Key, now: Duration) -> Redraw {
        if self.confirmation.is_some() {
            return self.drive_confirmation_key(dialog_key(key));
        }
        // A float is decoration of one answer, so the next key closes it.
        let closed = self.close_float();
        self.resolve_key(key, now).or(closed)
    }

    /// Resolves one key and applies what it names.
    fn resolve_key(&mut self, key: Key, now: Duration) -> Redraw {
        // A pending which-key sequence owns `Backspace` and steps back one
        // level with it. Without a pending sequence the resolver consumes
        // nothing, so the insert-mode delete, the prompt delete, and the
        // sidebar parent step all keep the key.
        if key == Key::plain(KeyCode::Backspace) {
            match self.resolver.step_back() {
                // The step always changes the breadcrumb of the footer, and
                // `settle` compares the hint rows alone, so the repaint cannot
                // depend on the rows of the two levels differing.
                StepBack::Shortened | StepBack::Cleared => return Redraw::Needed,
                StepBack::NoPrefix => {}
            }
        }
        let resolution = self.resolver.resolve(key, now);
        self.apply_resolution(resolution)
    }

    /// Applies what one resolution names.
    fn apply_resolution(&mut self, resolution: Resolution) -> Redraw {
        match resolution {
            Resolution::Command {
                command,
                count,
                register,
                operator,
            } => self.dispatch_command(command, count, register, operator),
            Resolution::Prompt(edit) => self.apply_prompt(edit),
            // A pending sequence and a cancelled sequence both change only the
            // which-key overlay, and `settle` publishes that change.
            Resolution::Pending | Resolution::Cancelled => Redraw::Skipped,
            // The Insert scope declares the editor as its text owner, so a
            // printable key becomes buffer text.
            Resolution::Text(value) => self.insert_typed(value),
            // No binding and no text owner took the key, so nothing changes.
            Resolution::NoMatch => Redraw::Skipped,
        }
    }

    /// Applies one semantic command.
    ///
    /// The window tree sees every command first, because it owns the split,
    /// focus, resize, and close commands. The editing state sees the rest.
    fn dispatch_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        operator: Option<PendingOperator>,
    ) -> Redraw {
        // The access of the instance decides before any owner sees the command,
        // so no view-only editor reaches a text change or a workspace write.
        // See `docs/embedding.md`.
        if self.access == EditorAccess::ViewOnly && command.authority() != CommandAuthority::Read {
            // A refused operator key arms nothing. This is the one gate of an
            // operator that changes text, because its target only reads.
            self.resolver.abort_operator();
            return self.refuse(Refusal::ViewOnly);
        }
        // Only the buffer of a Normal mode window arms an operator, so no other
        // owner takes its target.
        if let Some(operator) = operator {
            let cleared = self.clear_message();
            let outcome = self.edit(|editing, context, window| {
                editing.apply_operator(context, window, operator, command, count, register)
            });
            self.sync_context();
            return self.report(outcome).or(cleared);
        }
        // An open question and an open prompt line own the input, exactly as
        // they do for one resolved key. See `docs/input-actions.md`.
        if let Some(redraw) = self.route_to_open_line(command) {
            return redraw;
        }
        // The open review owns every key while it stays open, so a review key
        // never reaches a buffer. See `docs/diff-view.md`.
        if self.review_open {
            return self.apply_review_command(command, count);
        }
        if command == Command::OpenReview {
            return self.open_review();
        }
        let cleared = self.clear_message();
        // An open picker owns every key, so a picker key never reaches the
        // buffer of an editor window.
        if self.picker.is_some() {
            return self.apply_picker_command(command).or(cleared);
        }
        // The sidebar owns its own keys while it holds the focus. A command
        // that the sidebar does not own falls through, so a leader sequence
        // reaches its command from the sidebar as it does from a buffer. See
        // `docs/input-actions.md`.
        if self.sidebar_has_focus()
            && let Some(redraw) = self.apply_tree_command(command, count)
        {
            return redraw.or(cleared);
        }
        match command {
            Command::OpenFilePicker => return self.open_picker(PickerKind::Files).or(cleared),
            Command::OpenRipgrepPicker => return self.open_picker(PickerKind::Search).or(cleared),
            Command::OpenBufferPicker => return self.open_picker(PickerKind::Buffers).or(cleared),
            Command::OpenCommandLine => {
                if self.presentation.command_line_embedded() {
                    return self.open_prompt(PromptKind::CommandLine);
                }
                self.host_command_session = self
                    .host_command_session
                    .checked_add(1)
                    .expect("one editor cannot exhaust host command session identities");
                self.host_command_session_open = true;
                self.completion_walk = CompletionWalk::Unasked;
                self.note_request(InputRequest::OpenCommandLine {
                    session: self.host_command_session,
                });
                return Redraw::Skipped;
            }
            Command::OpenSearchPrompt => return self.open_prompt(PromptKind::Search),
            // The file and buffer commands reach the same paths as `:w`, `:q`,
            // and the buffer list, so both entry points behave alike.
            Command::SaveBuffer => {
                return self
                    .save_active(AfterSave::Stay, SaveIntent::Checked)
                    .or(cleared);
            }
            Command::SaveBufferAndClose => {
                return self
                    .save_active(self.close_after_save(), SaveIntent::Checked)
                    .or(cleared);
            }
            Command::SaveAllBuffers => {
                return self
                    .save_all_buffers(SaveIntent::Checked, RunEnd::Stay)
                    .or(cleared);
            }
            Command::UnloadBuffer => return self.unload_active().or(cleared),
            Command::CloseBuffer => return self.close_active().or(cleared),
            Command::CloseWindow => {
                return self.close_window(UnsavedChanges::Protect).or(cleared);
            }
            Command::ToggleComment => return self.toggle_comment().or(cleared),
            // A paste reads the system clipboard first, so the unnamed register
            // carries an external copy as well. A paste that names another
            // register reads that register alone, so it starts no clipboard
            // work. See `docs/clipboard.md`.
            Command::PasteAfter | Command::PasteBefore => {
                if Self::names_another_register(register) {
                    return self
                        .apply_editing_command(command, count, register)
                        .or(cleared);
                }
                let paste = ClipboardWork::Paste(PendingPaste {
                    command,
                    count,
                    register,
                    target: self.paste_target(),
                });
                return self.start_clipboard(paste).or(cleared);
            }
            // The language commands build one bounded request or read the
            // published diagnostics. None of them waits for a server.
            Command::GoToDefinition => {
                return self.ask_at_cursor(QueryPurpose::Definition).or(cleared);
            }
            Command::ShowHover => return self.ask_at_cursor(QueryPurpose::Hover).or(cleared),
            Command::ShowDiagnosticFloat => return self.show_diagnostic_float().or(cleared),
            Command::NextDiagnostic => {
                return self.jump_diagnostic(DiagnosticJump::Next).or(cleared);
            }
            Command::PreviousDiagnostic => {
                return self.jump_diagnostic(DiagnosticJump::Previous).or(cleared);
            }
            Command::NextSourceAnnotation => {
                return self
                    .next_source_annotation()
                    .unwrap_or(Redraw::Skipped)
                    .or(cleared);
            }
            Command::PreviousSourceAnnotation => {
                return self
                    .previous_source_annotation()
                    .unwrap_or(Redraw::Skipped)
                    .or(cleared);
            }
            // The jump list of the focused window. Both steps read the recorded
            // positions and start no request of their own.
            Command::JumpBack => return self.jump(JumpDirection::Backward).or(cleared),
            Command::JumpForward => return self.jump(JumpDirection::Forward).or(cleared),
            // The motions that Vim records as jumps. Every other motion, and
            // every half-page and full-page move, records nothing. The same key
            // as the target of an operator moves inside one change, so
            // it records nothing either. See `docs/input-actions.md`.
            Command::MoveFirstLine
            | Command::MoveLastLine
            | Command::MoveMatchingBracket
            | Command::SearchNext
            | Command::SearchPrevious => {
                self.record_jump();
                return self
                    .apply_editing_command(command, count, register)
                    .or(cleared);
            }
            Command::EndSearch => return self.end_search().or(cleared),
            Command::ToggleFormatOnSave => return self.toggle_format_on_save().or(cleared),
            Command::RevealInFileTree => return self.reveal_active_file().or(cleared),
            // Insert-mode text entry. The Insert scope binds these four keys,
            // because none of them types a character.
            Command::InsertLineBreak => return self.insert_line_break().or(cleared),
            Command::DeleteCharacterBefore => return self.delete_character_before().or(cleared),
            Command::DeleteWordBefore => return self.delete_word_before().or(cleared),
            Command::InsertIndent => return self.insert_indent().or(cleared),
            _ => {}
        }
        match self.windows.apply(command) {
            WindowOutcome::Ignored => {}
            WindowOutcome::Changed => {
                self.follow_focused_window();
                // A focus move can reach the sidebar, which owns its own keys.
                self.sync_context();
                return Redraw::Needed;
            }
            WindowOutcome::Unchanged => {
                // A focus move that changes nothing reached the outer edge of
                // this editor, so the host decides what lies beyond it.
                if let Some(direction) = focus_direction(command) {
                    self.note_request(InputRequest::FocusBoundary(direction));
                }
                return cleared;
            }
            WindowOutcome::LastWindow => {
                debug_assert!(false, "every window close passes through close_window");
            }
        }
        self.apply_editing_command(command, count, register)
            .or(cleared)
    }

    /// Routes one command to the open question or the open prompt line.
    ///
    /// [`PromptEdit::of_command`] owns the prompt mapping. An open dialog
    /// consumes every command that reached this boundary.
    fn route_to_open_line(&mut self, command: Command) -> Option<Redraw> {
        if self.confirmation.is_some() {
            return Some(self.drive_confirmation_key(DialogKey::Unsupported));
        }
        // An open picker owns its own chords above the query line, so only the
        // prompt commands reach the line itself.
        let edit = PromptEdit::of_command(command)?;
        self.prompt.as_ref()?;
        Some(self.apply_prompt(edit))
    }

    /// Applies one command to the buffer of the focused window.
    ///
    /// A deferred paste reaches the same entry point after its system clipboard
    /// read resolved, so both paths run the identical transition.
    fn apply_editing_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    ) -> Redraw {
        let auto = self.auto_indent(command);
        let outcome = self.edit(|editing, context, window| {
            editing.apply_indented_with_register(context, window, command, count, auto, register)
        });
        self.sync_context();
        self.report(outcome)
    }

    /// Points the session at the buffer of the focused window.
    ///
    /// A focus change, a split, and a close all move the focus. The session
    /// follows one active buffer, so it must follow that move. Otherwise a key
    /// would change a buffer that the focused window does not show.
    ///
    /// The move changes no cursor. Every window owns its cursor, its selection
    /// anchor, and its viewport, so a return to a window resumes exactly where
    /// it was. See `docs/windows.md`.
    fn follow_focused_window(&mut self) {
        let window = self.windows.focused_window();
        let Some(buffer) = self.windows.buffer(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        if self.active == buffer {
            return;
        }
        // A waiting operator belongs to the buffer that its key named.
        self.resolver.abort_operator();
        self.leave_edited_buffer();
        self.active = buffer;
        self.recent.touch(buffer);
        self.debug_assert_recent_loaded();
        self.source_change_emphasis = None;
        self.source_change_generation.invalidate();
        let path = self
            .buffers
            .get(buffer)
            .and_then(FileBuffer::target)
            .map(FileTarget::location);
        self.events.note_active_file(path);

        // The recorded matches belong to the previous buffer.
        self.search = None;
        // The key context follows the reset mode in the same step, so the shown
        // mode and the key resolution always agree.
        self.sync_context();
    }

    /// Ends the Insert session before the active buffer changes.
    ///
    /// The mode and the session describe the buffer that the keys changed, so
    /// the session removes an unused automatic indent there. The last change
    /// stays available to `.`.
    fn leave_edited_buffer(&mut self) {
        let buffer = self.active;
        let mut state = self.view_of(buffer);
        let mut editing = mem::take(&mut self.editing);
        if self.buffers.get(buffer).is_some() {
            let outcome = self.edit_buffer(
                buffer,
                None,
                &mut editing,
                &mut state,
                |editing, context, window| editing.leave_buffer(context, window),
            );
            self.report(outcome);
        }
        self.editing = editing;
    }

    /// Settles the automatic indent after the pointer moved the cursor of the
    /// focused window.
    fn settle_pointer_move(&mut self) {
        if self.editing.mode() == Mode::Insert {
            let outcome = self.edit(EditingState::leave_indent);
            self.report(outcome);
        }
    }

    /// Returns the selection that the focused window shows.
    ///
    /// The mode is global and belongs to the focused window, so no other window
    /// holds a selection.
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        let state = self.windows.state(self.windows.focused_window())?;
        self.editing.selection(self.buffer(), &state)
    }

    /// Returns the cursor of the focused window.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        let Some(state) = self.windows.state(self.windows.focused_window()) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return Cursor::ORIGIN;
        };
        state.cursor()
    }

    /// Places the cursor of the focused window at a line and a column.
    ///
    /// The command line `:<number>` and a language-service jump both reach this
    /// entry point. The caller reconciles the viewports afterwards.
    fn place_cursor(&mut self, line: usize, column: usize) {
        let Some(active) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let window = self.windows.focused_window();
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        self.editing.move_to(active.text(), state, line, column);
    }

    /// Returns the automatic indent that one command uses for a new line.
    ///
    /// Only `o`, `O`, a Visual selection move, and a repeat of one of them read
    /// the value. The session asks the accepted analysis of the current buffer
    /// version, and falls back to the previous-line rule when no result
    /// answers. The editor never waits for a parse result. See
    /// `docs/language-services.md`.
    fn auto_indent(&self, command: Command) -> AutoIndent {
        // `.` opens its line with the indent of the command that it repeats.
        let command = match command {
            Command::RepeatChange => self.editing.repeated_command().unwrap_or(command),
            _ => command,
        };
        let buffer = self.buffer();
        let cursor_line = self.cursor().line();
        // The moved block lands behind one line, so it takes the indent of a new
        // line at the end of that line. Only the editor knows which line that
        // is, because the line follows from the selection and the direction.
        if let Some(direction) = MoveDirection::of_command(command) {
            let landing = self
                .selection()
                .and_then(|selection| selection_move_indent_line(buffer, selection, direction));
            let Some(line) = landing else {
                return AutoIndent::PreviousLine;
            };
            return self.indent_level_after(line);
        }
        let byte = match command {
            // The new line opens after the text of the cursor line.
            Command::OpenLineBelow => return self.indent_level_after(cursor_line),
            // The new line opens before the text of the cursor line.
            Command::OpenLineAbove => buffer.char_to_byte(buffer.line_start(cursor_line)).get(),
            // Every other command ignores the value.
            _ => return AutoIndent::PreviousLine,
        };
        self.indent_level(byte)
    }

    /// Returns the syntax indent for a new line behind the text of one line.
    fn indent_level_after(&self, line: LineIndex) -> AutoIndent {
        let buffer = self.buffer();
        let end = buffer.line_len_chars(line);
        let Ok(column) = buffer.source_column(line, end) else {
            return AutoIndent::PreviousLine;
        };
        self.indent_level(
            buffer
                .char_to_byte(buffer.column_to_char(line, column))
                .get(),
        )
    }

    /// Returns the syntax indent for a new line at one byte offset.
    fn indent_level(&self, byte: usize) -> AutoIndent {
        let revision = self.buffer().revision();
        self.analysis
            .get(&self.active)
            .and_then(|entry| entry.syntax.indent_level(revision, byte))
            .map_or(AutoIndent::PreviousLine, |level| {
                AutoIndent::Levels(level.get())
            })
    }

    /// Toggles the line comment of the cursor line or of the selection.
    ///
    /// Only a language adapter knows the comment token of a path, so the
    /// session reads it here and hands it to the editor. A buffer without an
    /// adapter, or a language without a line token, stays unchanged and the
    /// message line reports the reason.
    fn toggle_comment(&mut self) -> Redraw {
        let comment = self
            .active_buffer()
            .path()
            .and_then(|path| self.languages.adapter(path).ok())
            .and_then(|adapter| adapter.comment().line_token());
        let outcome =
            self.edit(|editing, context, window| editing.toggle_comment(context, window, comment));
        self.sync_context();
        if outcome == CommandOutcome::Unhandled {
            self.set_message(NO_COMMENT_TOKEN_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        self.report(outcome)
    }

    /// Returns the number of cells that one indent level takes in the active
    /// buffer.
    ///
    /// Only a language adapter knows the width of its language, so the session
    /// reads it here and hands it to the editor, exactly as it does for the
    /// comment token. A buffer that no adapter serves answers `None`, so the
    /// settings width applies. `EditorSettings` owns the resolution order. See
    /// `docs/settings.md`.
    fn language_indent_width(&self, buffer: BufferId) -> Option<NonZeroU8> {
        self.buffers
            .get(buffer)
            .and_then(FileBuffer::path)
            .and_then(|path| self.languages.adapter(path).ok())
            .map(|adapter| adapter.indent_rule().width)
    }

    /// Runs one change against the buffer, the registers, and the focused
    /// viewport.
    ///
    /// The viewport travels out of the window tree and back in one place, so no
    /// caller can lose a scroll position.
    fn edit<F>(&mut self, change: F) -> CommandOutcome
    where
        F: FnOnce(
            &mut EditingState,
            &mut EditContext<'_>,
            &mut WindowState,
        ) -> kvim_editor::CommandResult,
    {
        let window = self.windows.focused_window();
        let Some(mut state) = self.windows.state(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return CommandOutcome::Unhandled;
        };
        let mut editing = mem::take(&mut self.editing);
        let outcome = self.edit_buffer(self.active, Some(window), &mut editing, &mut state, change);
        self.editing = editing;
        outcome
    }

    /// Runs one change against a named buffer and one view of it.
    ///
    /// The buffer can be hidden, so the caller holds the editing state and the
    /// view. `owner` names the window that receives that view. Without an owner
    /// the view is discarded.
    fn edit_buffer<F>(
        &mut self,
        buffer: BufferId,
        owner: Option<WindowId>,
        editing: &mut EditingState,
        state: &mut WindowState,
        change: F,
    ) -> CommandOutcome
    where
        F: FnOnce(
            &mut EditingState,
            &mut EditContext<'_>,
            &mut WindowState,
        ) -> kvim_editor::CommandResult,
    {
        let language_indent_width = self.language_indent_width(buffer);
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return CommandOutcome::Unhandled;
        };
        // The tree move reads the text as it was before the change, so the
        // snapshot must exist before the command runs. It shares the rope, so
        // it costs no text memory.
        let before = file.text().snapshot();
        let mut context = EditContext {
            buffer: file.text_mut(),
            settings: &self.settings,
            search: self.search.as_ref().map(|search| &search.query),
            language_indent_width,
            registers: &mut self.registers,
        };
        let result = change(editing, &mut context, state);
        let outcome = result.outcome();
        let applied = result.transaction();
        // Every text change passes one access gate before it reaches this
        // point, so a view-only editor produces no transaction at all. See
        // `docs/embedding.md`.
        debug_assert!(
            self.access == EditorAccess::ReadWrite || applied.is_none(),
            "view-only access refuses every text change before the buffer sees it"
        );
        let after = context.buffer.revision();
        self.advance_syntax(buffer, &before, after, applied);
        self.synchronize_language(buffer, &before, after, applied);
        if let Some(slot) = owner.and_then(|window| self.windows.state_mut(window)) {
            *slot = *state;
        }
        if after != before.revision() {
            if buffer == self.active {
                self.source_change_emphasis = None;
                self.source_change_generation.invalidate();
                if self.source_presentation_is_active() {
                    self.source_presentation = None;
                }
            }
            self.text_changed(buffer, owner);
            self.queue_recovery_checkpoint(buffer);
        }
        outcome
    }

    /// Sends the applied transaction of one buffer to its server.
    ///
    /// The changes come from the buffer as it was before the transaction, and
    /// they carry the version that the transaction produced. A change that the
    /// protocol cannot describe, such as an undo or a redo, opens the document
    /// again with its exact text instead.
    fn synchronize_language(
        &mut self,
        buffer: BufferId,
        before: &TextBuffer,
        after: BufferRevision,
        applied: Option<&EditTransaction>,
    ) {
        if after == before.revision() {
            return;
        }
        let Some(path) = self.document_path(buffer) else {
            return;
        };
        if self.language.awaits_open(buffer) {
            // The queued open already carries the newest text.
            return;
        }
        let Some(transaction) = applied else {
            self.language.mark_resync(buffer);
            return;
        };
        let Ok(changes) = content_changes(before, transaction) else {
            self.language.mark_resync(buffer);
            return;
        };
        self.queue_language(LanguageRequest::Change {
            buffer,
            path,
            revision: after,
            changes,
        });
    }

    /// Moves the reuse tree of one buffer over one applied transaction.
    ///
    /// The move costs one step for each change, so the next analysis reparses
    /// incrementally. A version that the session cannot move the tree over, such
    /// as an undo or a redo, drops the tree, and the next analysis parses the
    /// complete source instead of reusing a tree that describes other text.
    fn advance_syntax(
        &mut self,
        buffer: BufferId,
        before: &TextBuffer,
        after: BufferRevision,
        applied: Option<&EditTransaction>,
    ) {
        let Some(entry) = self.analysis.get_mut(&buffer) else {
            return;
        };
        let Some((version, tree)) = entry.reuse.take() else {
            return;
        };
        if version != before.revision() {
            return;
        }
        // One command commits at most one transaction. A longer list would need
        // the buffer between the transactions, which no caller holds.
        let Some(transaction) = applied else {
            if after == before.revision() {
                entry.reuse = Some((version, tree));
            }
            return;
        };
        entry.reuse = Some((after, tree.edited(before, transaction)));
    }

    /// Inserts one typed character while Insert mode is active.
    ///
    /// The shared resolver routes every printable key of the Insert scope to
    /// this text owner, so the session compares no key.
    fn insert_typed(&mut self, value: char) -> Redraw {
        let mut text = [0_u8; 4];
        self.insert_owned_text(value.encode_utf8(&mut text))
    }

    /// Inserts one run of literal text while Insert mode is active.
    ///
    /// One typed key, one bounded paste, and one host-supplied literal all
    /// reach this owner, so all three follow the identical rule.
    fn insert_owned_text(&mut self, text: &str) -> Redraw {
        if text.is_empty() {
            return Redraw::Skipped;
        }
        // Literal text names no target, so it never completes an operator.
        self.resolver.abort_operator();
        // An open dialog owns pasted text but does not treat it as an answer.
        if self.confirmation.is_some() {
            return Redraw::Skipped;
        }
        if let Some(prompt) = self.prompt.as_mut() {
            let change = prompt.paste(text);
            return self.line_changed(change);
        }
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        if self.editing.mode() != Mode::Insert {
            return Redraw::Skipped;
        }
        let text = text.to_owned();
        let outcome =
            self.edit(|editing, context, window| editing.insert_text(context, window, &text));
        self.report(outcome)
    }

    /// Opens a line break at the cursor.
    ///
    /// The `editor` module owns every text rule, so the break reaches its entry
    /// point. The break opens at the cursor, so the syntax indent answers for
    /// that byte offset.
    fn insert_line_break(&mut self) -> Redraw {
        let buffer = self.buffer();
        let byte = buffer.char_to_byte(self.cursor().position(buffer)).get();
        let auto = self.indent_level(byte);
        let outcome = self.edit(|editing, context, window| {
            editing.insert_line_break_indented(context, window, auto)
        });
        self.report(outcome)
    }

    /// Removes the character before the cursor.
    fn delete_character_before(&mut self) -> Redraw {
        let outcome =
            self.edit(|editing, context, window| editing.delete_backward(context, window));
        self.report(outcome)
    }

    /// Removes the word before the cursor.
    ///
    /// The delete also removes the blanks between the cursor and that word, so
    /// `Ctrl-W` matches Vim, readline, and every terminal shell.
    fn delete_word_before(&mut self) -> Redraw {
        let outcome =
            self.edit(|editing, context, window| editing.delete_word_backward(context, window));
        self.report(outcome)
    }

    /// Inserts one indent step.
    ///
    /// The indent settings decide between one tab character and the spaces of
    /// one indent level. `EditorSettings` resolves that width against the
    /// language of the buffer, so the tab key steps by the same width as the
    /// automatic indent and the `<` and `>` commands. See `docs/settings.md`.
    fn insert_indent(&mut self) -> Redraw {
        let indent = self.settings.indent;
        let text = if indent.expand_tab {
            let columns = indent.indent_columns(self.language_indent_width(self.active));
            " ".repeat(usize::from(columns.get()))
        } else {
            "\t".to_owned()
        };
        let outcome =
            self.edit(|editing, context, window| editing.insert_text(context, window, &text));
        self.report(outcome)
    }

    /// Opens one line prompt and moves input to it.
    ///
    /// The prompt returns input to the scope that owned it, so a file-tree
    /// prompt returns the keys to the sidebar. [`Self::prompt_seed`] is the
    /// one place that decides what text the line starts with and where its
    /// cursor stands, so every caller opens a prompt the same way.
    fn open_prompt(&mut self, kind: PromptKind) -> Redraw {
        let seed = self.prompt_seed(kind);
        self.prompt = Some(PromptLine::opened(kind, seed));
        // The new line asks for its own walk, and it asks when it first holds a
        // path argument. A seeded rename line asks for none either, because
        // `sync_completion_walk` only ever queues a walk for `CommandLine`.
        self.completion_walk = CompletionWalk::Unasked;
        self.sync_context();
        Redraw::Needed
    }

    /// Returns the text and the cursor that a new prompt line starts with.
    ///
    /// Every prompt starts empty, except the rename prompt, which starts with
    /// the name of the selected entry. A reader who wants to change one
    /// character of a long name then edits it in place, instead of typing the
    /// whole name again. Every prompt places the cursor after its text,
    /// except the rename prompt, which opens at the end of the stem, before
    /// the extension, because a reader edits the stem more often. See
    /// [`PromptSeed::before_extension`].
    ///
    /// A rename prompt while no entry is selected still starts empty; the
    /// submitted rename then reports [`TreeRefusal::NoSelection`], exactly as
    /// it did before the prompt seeded a name. See `docs/files.md`.
    fn prompt_seed(&mut self, kind: PromptKind) -> PromptSeed {
        match kind {
            PromptKind::Tree(TreePrompt::Rename) => {
                PromptSeed::before_extension(self.tree.begin_rename().unwrap_or_default())
            }
            PromptKind::CommandLine
            | PromptKind::Search
            | PromptKind::Tree(
                TreePrompt::AddFile | TreePrompt::AddDirectory | TreePrompt::Search,
            )
            | PromptKind::Picker => PromptSeed::after(String::new()),
        }
    }

    /// Opens one confirmation and moves input to it.
    ///
    /// The confirmation returns input to the owner that held it, exactly as a
    /// prompt does, so a question of the file-tree sidebar returns the keys to
    /// the sidebar, and a question over an open prompt returns them to that
    /// prompt. At most one question waits, so a request while another one waits
    /// opens nothing and changes nothing.
    pub(super) fn open_confirmation(
        &mut self,
        question: impl Into<String>,
        action: ConfirmedAction,
    ) -> ConfirmationRequest {
        if self.confirmation.is_some() {
            return ConfirmationRequest::Refused;
        }
        let question = clip_message_line(question);
        // The question of a changed file names its answers itself.
        let text = match action {
            ConfirmedAction::OverwriteChanged { .. } => question.clone(),
            _ => format!("{question} (y/n)"),
        };
        let dialog = Dialog::new(
            question,
            std::iter::empty::<String>(),
            [
                DialogChoice::new(YesNo::Yes, "Yes").with_direct_key('y'),
                DialogChoice::new(YesNo::No, "No").with_direct_key('n'),
            ],
            YesNo::No,
            YesNo::No,
        )
        .expect("Kvim's fixed yes/no dialog meets every published bound")
        .with_icon('⚠')
        .expect("the warning sign occupies one terminal cell");
        self.confirmation = Some(OpenQuestion::Confirm(Confirmation {
            face: QuestionFace::new(Some(dialog), text, YES_NO),
            action,
        }));
        self.sync_context();
        ConfirmationRequest::Opened
    }

    /// Reports whether the open question waits for the frame that shows it.
    ///
    /// Input that the shell reads before that frame cannot answer it.
    pub(crate) fn question_awaits_frame(&self) -> bool {
        self.confirmation
            .as_ref()
            .is_some_and(OpenQuestion::awaits_frame)
    }

    /// Drives one portable key through the generic dialog.
    fn drive_confirmation_key(&mut self, key: DialogKey) -> Redraw {
        if let Some(OpenQuestion::Confirm(confirmation)) = &self.confirmation
            && matches!(
                confirmation.action,
                ConfirmedAction::OverwriteChanged { .. }
            )
        {
            // The answer writes over work of another program, so it follows
            // Neovim: only `y` writes, and no focus and no `Enter` answers.
            if !confirmation.face.is_visible() {
                return Redraw::Skipped;
            }
            return match key {
                DialogKey::Char('y' | 'Y') => self.answer_confirmation(YesNo::Yes),
                DialogKey::Char('n' | 'N') | DialogKey::Esc | DialogKey::CtrlC => {
                    self.answer_confirmation(YesNo::No)
                }
                _ => Redraw::Skipped,
            };
        }
        let input = match self.confirmation.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.key(key),
            Some(OpenQuestion::Recovery(question)) => {
                let input = question.face.key(key);
                return self.answer_recovery(input);
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Redraw::Skipped;
            }
        };
        self.apply_confirmation_input(input)
    }

    fn apply_confirmation_input(&mut self, input: QuestionInput<YesNo>) -> Redraw {
        match input {
            QuestionInput::Answered(answer) => self.answer_confirmation(answer),
            QuestionInput::Moved => Redraw::Needed,
            QuestionInput::Ignored => Redraw::Skipped,
        }
    }

    /// Drives one portable pointer event through the last rendered placement.
    fn drive_confirmation_pointer(&mut self, event: DialogPointerEvent) -> Redraw {
        let input = match self.confirmation.as_mut() {
            Some(OpenQuestion::Confirm(confirmation)) => confirmation.face.pointer(event),
            Some(OpenQuestion::Recovery(question)) => {
                let input = question.face.pointer(event);
                return self.answer_recovery(input);
            }
            None => {
                debug_assert!(false, "dialog input requires one open confirmation");
                return Redraw::Skipped;
            }
        };
        self.apply_confirmation_input(input)
    }

    /// Closes the open confirmation and runs only its affirmative action.
    fn answer_confirmation(&mut self, answer: YesNo) -> Redraw {
        let Some(OpenQuestion::Confirm(confirmation)) = self.confirmation.take() else {
            debug_assert!(false, "an answer requires one open confirmation");
            return Redraw::Skipped;
        };
        self.sync_context();
        match (answer, confirmation.action) {
            // The writes that waited for the change still run.
            (YesNo::No, ConfirmedAction::Overwrite { .. }) => {
                self.start_waiting().or(Redraw::Needed)
            }
            (
                answer,
                ConfirmedAction::OverwriteChanged {
                    buffer,
                    found,
                    then,
                    format,
                    run,
                },
            ) => {
                let redraw = match answer {
                    YesNo::Yes => {
                        self.start_buffer_save(buffer, then, format, run, SaveGoal::Approved(found))
                    }
                    YesNo::No => self.keep_changed_file(buffer, then, run),
                };
                // The operations that waited for this save run now.
                self.start_waiting().or(redraw).or(Redraw::Needed)
            }
            (YesNo::No, _) => Redraw::Needed,
            (YesNo::Yes, action) => self.perform_confirmed(action).or(Redraw::Needed),
        }
    }

    /// Reports whether the open question follows the result of a file
    /// operation, so held input never answers it and nothing starts before the
    /// answer.
    fn asks_about_result(&self) -> bool {
        matches!(
            &self.confirmation,
            Some(OpenQuestion::Confirm(Confirmation {
                action: ConfirmedAction::OverwriteChanged { .. }
                    | ConfirmedAction::Overwrite { .. },
                ..
            }))
        )
    }

    /// Continues after a save that leaves a changed file as it is.
    ///
    /// A closing save then acts as `:q`, as Neovim does, and a write of every
    /// modified buffer goes on with the next buffer.
    fn keep_changed_file(
        &mut self,
        buffer: BufferId,
        then: AfterSave,
        run: Option<SaveAllRun>,
    ) -> Redraw {
        if let Some(run) = run {
            return self.advance_save_all(run, SaveRun::Kept);
        }
        match then {
            AfterSave::Stay => Redraw::Needed,
            AfterSave::CloseWindow(window) => self.close_saved_window(window, buffer),
        }
    }

    /// Asks before a save replaces a file that changed on disk (D-009).
    fn ask_overwrite_changed(
        &mut self,
        buffer: BufferId,
        found: FileIdentity,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
    ) -> Redraw {
        let Some(name) = self.buffers.get(buffer).map(|file| file.name().to_owned()) else {
            return Redraw::Skipped;
        };
        // The record of a recovery question stays undecided, so kvim asks
        // about it again after this answer.
        if matches!(self.confirmation, Some(OpenQuestion::Recovery(_))) {
            self.confirmation = None;
        }
        // A half-typed key sequence ends here, so it cannot run after the
        // answer.
        let _ = self.resolver.cancel();
        let action = ConfirmedAction::OverwriteChanged {
            buffer,
            found,
            then,
            format,
            run: run.clone(),
        };
        let question = format!("{name} changed on disk. Overwrite it? (y/n)");
        if self.open_confirmation(question, action) == ConfirmationRequest::Opened {
            return Redraw::Needed;
        }
        // Another question owns the keys, so kvim keeps the file.
        self.fail_save(
            format!("cannot save {name}: the file changed on disk; use :w! to overwrite it"),
            run,
        )
    }

    /// Opens one question of an action that destroys data.
    ///
    /// Every question of this entry point follows a key that the user pressed,
    /// and an open question owns every key, so no second question can reach this
    /// point. A refusal therefore names a defect, and it destroys nothing. The
    /// overwrite question follows a worker result instead, so it opens the
    /// confirmation directly and handles the refusal itself.
    fn ask_confirmation(&mut self, question: String, action: ConfirmedAction) -> Redraw {
        match self.open_confirmation(question, action) {
            ConfirmationRequest::Opened => {}
            ConfirmationRequest::Refused => debug_assert!(
                false,
                "the resolver hands every key to the open confirmation"
            ),
        }
        Redraw::Needed
    }

    /// Performs the action that one confirmed question named.
    fn perform_confirmed(&mut self, action: ConfirmedAction) -> Redraw {
        match action {
            // The tree stages the removal here, not when the question opened,
            // so a watcher event that dropped the entry meanwhile refuses it.
            ConfirmedAction::DeleteEntries { entries } => {
                let staged = self.tree.stage_delete(entries);
                self.start_tree_mutation(staged)
            }
            // The worker stages the operation again here, so a destination
            // that changed while the question waited refuses the overwrite.
            ConfirmedAction::Overwrite {
                change,
                destinations,
            } => self.start_tree_overwrite(change, destinations),
            // The reload names its buffer, so it reads the file of the buffer
            // that the question named, never of the focused window.
            ConfirmedAction::DiscardOnReload { buffer } => {
                self.reload_buffer(buffer, UnsavedText::Discard)
            }
            ConfirmedAction::OverwriteChanged { .. } => {
                debug_assert!(
                    false,
                    "the answer handles the question about a changed file"
                );
                Redraw::Skipped
            }
            #[cfg(test)]
            ConfirmedAction::Report => {
                self.set_message("the confirmation reached its action", MessageLevel::Info);
                Redraw::Needed
            }
        }
    }

    /// Returns the scope that owns the keys while no prompt is open.
    fn input_scope(&self) -> BindingScope {
        if self.review_open {
            BindingScope::Review
        } else if self.picker.is_some() {
            BindingScope::Picker
        } else if self.sidebar_has_focus() {
            BindingScope::Sidebar
        } else {
            BindingScope::Mode(self.editing.mode())
        }
    }

    /// Opens one picker over the complete terminal.
    ///
    /// The picker reads its query through the prompt of the message line, which
    /// its own overlay shows, so the editor opens no second input mechanism.
    /// The buffer picker receives its candidates at once, and the other two ask
    /// the bounded services for theirs. See `docs/files.md`.
    fn open_picker(&mut self, kind: PickerKind) -> Redraw {
        let root = Arc::clone(&self.root);
        let buffers = match kind {
            PickerKind::Buffers => self.buffer_candidates(),
            PickerKind::Files | PickerKind::Search => Vec::new(),
        };
        self.picker = Some(PickerState::open(kind, root, buffers));
        self.open_prompt(PromptKind::Picker)
    }

    /// Returns one candidate for every loaded buffer.
    fn buffer_candidates(&self) -> Vec<Candidate> {
        let root = self.tree.tree().root();
        self.buffers
            .ids()
            .into_iter()
            .filter_map(|id| {
                let file = self.buffers.get(id)?;
                // A path outside the root shows as the window bar shows it.
                let path = file.target().map(|target| match target.contained() {
                    Some(_) => target.as_path().to_path_buf(),
                    None => PathBuf::from(home_label(target.as_path(), self.tree.home())),
                });
                Some(Candidate::buffer(root, id, path.as_deref(), file.name()))
            })
            .collect()
    }

    /// Applies one semantic command while a picker owns the keys.
    fn apply_picker_command(&mut self, command: Command) -> Redraw {
        // The picker holds no terminal size, so the half-page step reads the
        // visible result rows from the layout, as the scroll path does.
        let rows_visible = usize::from(picker_areas(self.area).results.height);
        let Some(picker) = self.picker.as_mut() else {
            debug_assert!(false, "the caller checked that one picker is open");
            return Redraw::Skipped;
        };
        match command {
            Command::PickerSelectNext => picker.select_next(),
            Command::PickerSelectPrevious => picker.select_previous(),
            Command::PickerSelectPageNext => picker.select_page_next(rows_visible),
            Command::PickerSelectPagePrevious => picker.select_page_previous(rows_visible),
            // The picker table holds no other command.
            _ => return Redraw::Skipped,
        }
        Redraw::Needed
    }

    /// Opens the accepted row and closes the picker.
    ///
    /// A row that names a file opens it at the matched line. A row that names a
    /// loaded buffer needs no file read at all.
    fn accept_picker(&mut self, picker: Option<&PickerState>) -> Redraw {
        let Some(acceptance) = picker.and_then(PickerState::accept) else {
            // An empty result list accepts nothing, and the closed picker
            // restores the previous view.
            return Redraw::Needed;
        };
        // The accepted row moves the cursor, and it can also change the buffer
        // of the focused window, so the position under the picker joins the
        // list before either move.
        self.record_jump();
        // A picker that opened over the file sidebar gives the keys to the
        // chosen file, as a picker of Neovim does.
        let window = self.windows.focused_window();
        self.windows.focus_region(window);
        self.sync_context();
        match acceptance {
            Acceptance::ShowBuffer { buffer } => self.switch_to(buffer).or(Redraw::Needed),
            Acceptance::OpenFile {
                path,
                line,
                byte_column,
            } => {
                let position = DocumentPosition::new(
                    u32::try_from(line).unwrap_or(u32::MAX),
                    u32::try_from(byte_column).unwrap_or(0),
                );
                self.open_at(path, PendingPosition::Document(position))
                    .or(Redraw::Needed)
            }
        }
    }

    /// Moves the query of the open picker to the text of its prompt.
    fn sync_picker_query(&mut self) {
        let query = self
            .prompt
            .as_ref()
            .filter(|prompt| prompt.kind == PromptKind::Picker)
            .map(|prompt| prompt.line.text().to_owned());
        let (Some(query), Some(picker)) = (query, self.picker.as_mut()) else {
            return;
        };
        picker.set_query(&query);
    }

    /// Asks for the workspace walk when the line first holds a path argument.
    ///
    /// Most command lines take no path, so `:w`, `:q`, and a line number ask
    /// for no walk of the workspace at all. The parser owns the rule that names
    /// the command that takes a path, so the parser and the completion can
    /// never disagree about it.
    ///
    /// The state of the walk records the request of the line, so every later
    /// character of that line asks for no second walk. See `docs/files.md`.
    fn sync_completion_walk(&mut self) {
        if !matches!(self.completion_walk, CompletionWalk::Unasked) {
            return;
        }
        let takes_path = self.prompt.as_ref().is_some_and(|prompt| {
            prompt.kind == PromptKind::CommandLine
                && CommandLineCommand::path_argument(prompt.line.text()).is_some()
        });
        if !takes_path {
            return;
        }
        self.completion_walk = CompletionWalk::Queued(PickerRequest::Files {
            root: Arc::clone(&self.root),
        });
    }

    /// Takes the picker request that the event loop must submit.
    ///
    /// The session never walks the workspace, never runs `rg`, and never reads
    /// a preview, so the event loop hands the request to the bounded worker or
    /// process service. See `docs/responsiveness.md`.
    pub fn take_picker_request(&mut self) -> Option<PickerRequest> {
        self.picker.as_mut()?.take_request()
    }

    /// Applies one completed picker operation as one state transition.
    ///
    /// A result that reaches no open picker changes nothing, because the reader
    /// already closed the overlay that asked for it.
    #[must_use]
    pub fn apply_picker_result(&mut self, result: PickerResult) -> Redraw {
        let Some(picker) = self.picker.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.apply_result(result);
        self.reconcile_picker();
        redraw
    }

    /// Takes the workspace walk that the open command line asked for.
    ///
    /// The session walks no directory, so the event loop hands the request to
    /// the bounded worker service. The command line keeps every key while the
    /// walk runs. See `docs/responsiveness.md`.
    pub fn take_completion_request(&mut self) -> Option<PickerRequest> {
        self.completion_walk.take_request()
    }

    /// Queues one host-owned path completion without owning its line editing.
    pub fn request_host_command_completion(
        &mut self,
        session: u64,
        request: u64,
        line: &str,
    ) -> bool {
        if !self.host_command_session_open
            || session != self.host_command_session
            || request == 0
            || CommandLineCommand::path_argument(line).is_none()
            || line.chars().count() > COMMAND_LINE_CHARS_MAX
        {
            return false;
        }
        self.completion_walk = CompletionWalk::HostQueued {
            session,
            request,
            line: line.to_owned(),
            work: PickerRequest::Files {
                root: Arc::clone(&self.root),
            },
        };
        true
    }

    /// Takes one completed host-owned command completion.
    pub fn take_host_command_completion(&mut self) -> Option<(u64, u64, Vec<String>)> {
        let CompletionWalk::HostTaken { files: Some(_), .. } = &self.completion_walk else {
            return None;
        };
        let CompletionWalk::HostTaken {
            session,
            request,
            line,
            files: Some(files),
        } = mem::replace(&mut self.completion_walk, CompletionWalk::Unasked)
        else {
            unreachable!("the preceding match validates a finished host completion");
        };
        // The line of a host is no typed text, so nothing in it expands.
        Some((
            session,
            request,
            command_line_candidates(&line, &files, None),
        ))
    }

    /// Reports whether one host-owned session is current.
    pub fn host_command_session_is_current(&self, session: u64) -> bool {
        self.host_command_session_open && session == self.host_command_session
    }

    /// Closes the addressed host-owned command line.
    pub fn close_host_command_session(&mut self, session: u64) -> bool {
        if !self.host_command_session_open || session != self.host_command_session {
            return false;
        }
        self.host_command_session_open = false;
        self.completion_walk = CompletionWalk::Unasked;
        true
    }

    /// Applies the finished workspace walk of the command-line completion.
    ///
    /// The list opens on the next completion key, so the result changes no
    /// visible state and requests no frame.
    ///
    /// A result that reaches a closed command line changes nothing, because the
    /// user already left the line that asked for it. A line that asked for no
    /// walk holds no result either.
    #[must_use]
    pub fn apply_completion_result(&mut self, result: PickerResult) -> Redraw {
        let PickerResult::Candidates { candidates, .. } = result else {
            debug_assert!(
                false,
                "the command line asks for one workspace walk and for no preview"
            );
            return Redraw::Skipped;
        };
        if let CompletionWalk::HostTaken { files, .. } = &mut self.completion_walk {
            *files = Some(candidates);
            return Redraw::Skipped;
        }
        debug_assert!(
            self.prompt.is_some() || matches!(self.completion_walk, CompletionWalk::Unasked),
            "the closed prompt drops the walk of the line that asked for it"
        );
        let CompletionWalk::Taken(files) = &mut self.completion_walk else {
            return Redraw::Skipped;
        };
        *files = candidates;
        Redraw::Skipped
    }

    /// Reports that one picker request produced no result.
    ///
    /// A missing external command is a normal state. The editor names it once
    /// and stays fully usable without the search picker.
    #[must_use]
    pub fn abandon_picker_request(&mut self, slot: PickerSlot, failure: PickerFailure) -> Redraw {
        let Some(picker) = self.picker.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.abandon(slot, failure);
        if failure == PickerFailure::CommandMissing && !self.ripgrep_reported {
            self.ripgrep_reported = true;
            self.set_message(RIPGREP_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        redraw
    }

    /// Moves the visible result rows so the selected row stays visible.
    fn reconcile_picker(&mut self) {
        let rows = usize::from(picker_areas(self.area).results.height);
        if let Some(picker) = self.picker.as_mut() {
            picker.reconcile(rows);
        }
    }

    /// Reconciles the completion viewport after selection, data, or geometry changes.
    fn reconcile_completion(&mut self) {
        let Some(layout) = self.completion_layout() else {
            return;
        };
        let Some(prompt) = self.prompt.as_mut() else {
            debug_assert!(false, "the completion layout belongs to an open prompt");
            return;
        };
        let Some(completion) = prompt.completion.as_ref() else {
            debug_assert!(false, "the completion layout belongs to an open completion");
            return;
        };
        prompt
            .completion_viewport
            .set_height_rows(u16::try_from(layout.shown).unwrap_or(u16::MAX));
        prompt.completion_viewport.reconcile(
            completion
                .candidates()
                .iter()
                .map(|_| ListItem::new(NonZeroU16::MIN)),
            Some(completion.selected_row()),
        );
    }

    /// Applies one edit of the open prompt line.
    ///
    /// The line answers every edit that changes text or moves the cursor. The
    /// two completion keys, the accept, and the cancel end a prompt that this
    /// session owns, so the line reports them back and the arms below run them.
    fn apply_prompt(&mut self, edit: PromptEdit) -> Redraw {
        let Some(prompt) = self.prompt.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Redraw::Skipped;
        };
        // The prompt kind owns this policy so embedded hosts and this session
        // apply the same empty-backspace behavior. A backspace at the start of
        // written text and `Ctrl-W` still leave the prompt open.
        let empty_backspace_cancels = edit == PromptEdit::DeleteBackward
            && prompt.line.text().is_empty()
            && prompt.kind.cancels_on_empty_backspace();
        if empty_backspace_cancels {
            self.close_prompt();
            return Redraw::Needed;
        }
        match prompt.apply(edit) {
            LineChange::Deferred => match edit {
                PromptEdit::CompleteNext => self.complete_prompt(CompletionCycle::Next),
                PromptEdit::CompletePrevious => self.complete_prompt(CompletionCycle::Previous),
                PromptEdit::Cancel => self.cancel_prompt(),
                PromptEdit::Accept => self.accept_prompt(),
                _ => {
                    debug_assert!(false, "`EditedLine` answers every other edit itself");
                    Redraw::Skipped
                }
            },
            change => self.line_changed(change),
        }
    }

    /// Follows one change of the open prompt line.
    fn line_changed(&mut self, change: LineChange) -> Redraw {
        match change {
            // A changed line changes what the picker searches for and what the
            // completion walk collects.
            LineChange::TextChanged => {
                self.sync_picker_query();
                self.sync_completion_walk();
                Redraw::Needed
            }
            // A motion changes no text, so neither the picker query nor the
            // completion walk needs a second look.
            LineChange::CursorMoved => Redraw::Needed,
            LineChange::Unchanged | LineChange::Deferred => Redraw::Skipped,
        }
    }

    /// Cancels the open prompt, or the candidate list above it.
    ///
    /// The open candidate list takes the cancel first and restores the typed
    /// text, so a second cancel closes the prompt. Only the command line
    /// completes, so no picker query changes here.
    fn cancel_prompt(&mut self) -> Redraw {
        let Some(prompt) = self.prompt.as_mut() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Redraw::Skipped;
        };
        if let Some(completion) = prompt.completion.take() {
            let restored = prompt.line.write(completion.into_typed());
            debug_assert_eq!(
                restored,
                LineChange::TextChanged,
                "the typed text stood inside the bound of this line before the menu opened"
            );
            return Redraw::Needed;
        }
        self.close_prompt();
        Redraw::Needed
    }

    /// Writes the next or the previous completion candidate into the prompt.
    ///
    /// Only the command line offers candidates today. Every other prompt reads
    /// text alone, so it ignores the two completion keys. See
    /// `docs/input-actions.md`.
    ///
    /// The producer reads the collected workspace files and no directory, so
    /// the key never waits for the filesystem.
    fn complete_prompt(&mut self, cycle: CompletionCycle) -> Redraw {
        let paths = self.path_context();
        let Self {
            prompt,
            completion_walk,
            ..
        } = self;
        let Some(prompt) = prompt.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Redraw::Skipped;
        };
        if prompt.kind != PromptKind::CommandLine {
            return Redraw::Skipped;
        }
        let outcome = prompt.complete(
            |line| command_line_candidates(line, completion_walk.files(), Some(&paths)),
            cycle,
        );
        match outcome {
            // A line that names no command, and a path that the collected files
            // do not hold, are both normal states of a line that the user still
            // types, so the miss reports nothing.
            CompletionOutcome::Missed => Redraw::Skipped,
            CompletionOutcome::Completed | CompletionOutcome::Listed => Redraw::Needed,
        }
    }

    /// Runs the accepted prompt line and closes the prompt.
    fn accept_prompt(&mut self) -> Redraw {
        let Some(prompt) = self.prompt.take() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Redraw::Skipped;
        };
        // The picker lives exactly as long as its prompt, so the accepted row
        // leaves the session with it.
        let picker = self.picker.take();
        self.close_prompt();
        match prompt.kind {
            PromptKind::CommandLine => self.run_command_line(prompt.line.text()),
            PromptKind::Search => self.run_search(prompt.line.text()),
            PromptKind::Tree(tree) => self.run_tree_prompt(tree, prompt.line.text()),
            PromptKind::Picker => self.accept_picker(picker.as_ref()),
        }
    }

    /// Runs one parsed command-line command.
    #[doc(hidden)]
    pub fn run_command_line_command(&mut self, command: CommandLineCommand) -> Redraw {
        if self.holds_input() {
            return self.hold_input(HeldInput::CommandLine(command));
        }
        self.run_parsed_command_line(command, PathSyntax::Literal)
    }

    /// Runs one parsed command line.
    fn run_command_line(&mut self, line: &str) -> Redraw {
        let command = match CommandLineCommand::parse(line) {
            Ok(command) => command,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        self.run_parsed_command_line(command, PathSyntax::Typed)
    }

    /// Returns the path that one command names, or reports the refusal.
    fn command_path(
        &mut self,
        syntax: PathSyntax,
        given: &Path,
        verb: &str,
    ) -> Result<PathBuf, Redraw> {
        // The parser builds every path of a typed line from its text.
        let (PathSyntax::Typed, Some(typed)) = (syntax, given.to_str()) else {
            return Ok(given.to_path_buf());
        };
        let paths = self.path_context();
        expand_path(
            typed,
            paths.current.as_deref(),
            paths.home.as_deref(),
            paths.variable,
        )
        .map_err(|error| {
            self.set_message(
                format!("cannot {verb} {typed}: {error}"),
                MessageLevel::Error,
            );
            Redraw::Needed
        })
    }

    /// Returns the values that a typed path expands with.
    fn path_context(&self) -> PathContext {
        let root = self.root.as_path().to_path_buf();
        let current = self
            .active_buffer()
            .path()
            .map(|path| path.strip_prefix(&root).unwrap_or(path).to_path_buf());
        PathContext {
            root,
            current,
            home: self.home_directory.clone(),
            variable: self.variables,
        }
    }

    /// Runs `:x`, which writes a modified buffer only and then acts as `:q`.
    fn exit_active(&mut self, intent: SaveIntent) -> Redraw {
        if self.active_buffer().is_modified() {
            return self.save_active(self.close_after_save(), intent);
        }
        self.close_window(UnsavedChanges::Protect)
    }

    fn run_parsed_command_line(
        &mut self,
        command: CommandLineCommand,
        syntax: PathSyntax,
    ) -> Redraw {
        match command {
            CommandLineCommand::Write => {
                return self.save_active(AfterSave::Stay, SaveIntent::Checked);
            }
            CommandLineCommand::WriteForce => {
                return self.save_active(AfterSave::Stay, SaveIntent::Force);
            }
            CommandLineCommand::WriteTo(path) => {
                return self.save_to(path, syntax, SaveIntent::Checked, AfterSave::Stay);
            }
            CommandLineCommand::WriteToForce(path) => {
                return self.save_to(path, syntax, SaveIntent::Force, AfterSave::Stay);
            }
            CommandLineCommand::WriteQuit => {
                return self.save_active(self.close_after_save(), SaveIntent::Checked);
            }
            CommandLineCommand::WriteQuitTo(path) => {
                let then = self.close_after_save();
                return self.save_to(path, syntax, SaveIntent::Checked, then);
            }
            CommandLineCommand::WriteQuitForce => {
                return self.save_active(self.close_after_save(), SaveIntent::Force);
            }
            CommandLineCommand::WriteQuitForceTo(path) => {
                let then = self.close_after_save();
                return self.save_to(path, syntax, SaveIntent::Force, then);
            }
            CommandLineCommand::Exit => return self.exit_active(SaveIntent::Checked),
            CommandLineCommand::ExitForce => return self.exit_active(SaveIntent::Force),
            CommandLineCommand::WriteAll => {
                return self.save_all_buffers(SaveIntent::Checked, RunEnd::Stay);
            }
            CommandLineCommand::WriteAllForce => {
                return self.save_all_buffers(SaveIntent::Force, RunEnd::Stay);
            }
            CommandLineCommand::WriteQuitAll => {
                return self.save_all_buffers(SaveIntent::Checked, RunEnd::Quit);
            }
            CommandLineCommand::Edit(typed) => return self.open_typed(typed, syntax),
            CommandLineCommand::Reload => return self.reload_active(UnsavedChanges::Protect),
            CommandLineCommand::ReloadDiscard => {
                return self.reload_active(UnsavedChanges::Discard);
            }
            CommandLineCommand::Recover => return self.recover_active(),
            CommandLineCommand::Log => return self.open_log(),
            CommandLineCommand::Diagnostics => return self.open_diagnostics(),
            CommandLineCommand::Quit => return self.close_window(UnsavedChanges::Protect),
            CommandLineCommand::QuitDiscard => {
                return self.close_window(UnsavedChanges::Discard);
            }
            CommandLineCommand::QuitAll => return self.quit_all(UnsavedChanges::Protect),
            CommandLineCommand::QuitAllDiscard => return self.quit_all(UnsavedChanges::Discard),
            CommandLineCommand::GoToLine(line) => {
                // `:<number>` is a jump, so the line under the command line
                // joins the list before the cursor leaves it.
                self.record_jump();
                let target = usize::try_from(line.get()).unwrap_or(usize::MAX);
                self.place_cursor(target - 1, 0);
            }
        }
        Redraw::Needed
    }

    /// Opens one snapshot of the editor log in a new buffer.
    ///
    /// The snapshot is a value, so the buffer never changes while it is open,
    /// and an edit of that buffer changes no entry. A second call opens a
    /// second buffer that holds the log of that later moment. The call reads
    /// editor state only, so it performs no filesystem work. See
    /// `docs/windows.md`.
    fn open_log(&mut self) -> Redraw {
        let snapshot = self.log.snapshot();
        self.open_generated(LOG_BUFFER_NAME, &snapshot, self.windows.focused_window())
    }

    /// Opens one generated text in a new buffer of the named window.
    ///
    /// The buffer is an ordinary scratch buffer that carries no path, so the
    /// reader edits it, searches it, and closes it as any other buffer. The
    /// caller owns the text, so this step performs no filesystem work. See
    /// `docs/windows.md`.
    fn open_generated(&mut self, name: &str, snapshot: &str, window: WindowId) -> Redraw {
        let text = match TextBuffer::from_text(
            snapshot,
            kvim_core::BufferBytesMax::new(self.settings.files.max_file_bytes)
                .expect("settings are realized"),
        ) {
            Ok(text) => text,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        let buffer = FileBuffer::generated(name, text);
        let Some(id) = self.buffers.insert(buffer) else {
            self.report_buffer_limit();
            return Redraw::Needed;
        };
        self.show_loaded(window, id, None).or(Redraw::Needed)
    }

    /// Opens the host report of this machine in a new buffer.
    ///
    /// The report names every external program that kvim runs, so the probe
    /// reads the executable search path. The event loop reads no path, so the
    /// command queues one bounded job and the buffer opens when the job
    /// answers. The message line reports that the probe runs, and the editor
    /// stays fully usable while it runs. A second command reports the same
    /// state and starts no second probe. See `docs/architecture.md`.
    fn open_diagnostics(&mut self) -> Redraw {
        if matches!(self.host_probe, HostProbe::Unasked) {
            let root = self.tree.tree().root().to_path_buf();
            self.host_probe = HostProbe::Queued {
                request: HostReportRequest::new(self.languages, HostWorkspace::Resolved { root }),
                window: self.windows.focused_window(),
            };
        }
        self.set_message(HOST_REPORT_RUNNING, MessageLevel::Info);
        Redraw::Needed
    }

    /// Takes the host probe that the `:diagnostics` command asked for.
    ///
    /// The session reads no executable search path, so the event loop hands the
    /// request to the bounded worker service. See `docs/responsiveness.md`.
    pub fn take_host_request(&mut self) -> Option<HostReportRequest> {
        self.host_probe.take_request()
    }

    /// Opens the finished host report in a new buffer.
    ///
    /// A report that reaches no running probe changes nothing, because the
    /// session already abandoned the request that asked for it.
    #[must_use]
    pub fn apply_host_report(&mut self, report: &str) -> Redraw {
        let HostProbe::Running { window } = self.host_probe else {
            return Redraw::Skipped;
        };
        self.host_probe = HostProbe::Unasked;
        // The probe answered, so the note that named the wait is stale.
        let cleared = self.clear_message();
        self.open_generated(HOST_BUFFER_NAME, report, window)
            .or(cleared)
    }

    /// Reports that one host probe produced no report.
    ///
    /// The user asked for the report, so the failure reaches the message line
    /// and the next `:diagnostics` starts a fresh probe.
    #[must_use]
    pub fn abandon_host_request(&mut self, failure: HostProbeFailure) -> Redraw {
        self.host_probe = HostProbe::Unasked;
        self.set_message(failure.message(), MessageLevel::Error);
        Redraw::Needed
    }

    /// Reports that the buffer list holds no room for another buffer.
    fn report_buffer_limit(&mut self) {
        self.set_message(
            format!("the editor holds the maximum of {BUFFERS_MAX} buffers"),
            MessageLevel::Error,
        );
    }

    /// Opens one host path in the focused window.
    ///
    /// The command line and the standalone start argument both name a path
    /// that a user typed, so this boundary turns that path into one contained
    /// path and hands it to [`Session::open`]. A path outside the worktree
    /// root reports its refusal and opens nothing.
    ///
    /// A host that already holds one validated [`WorktreeRelativePath`] calls
    /// [`Session::open`] instead, because that path needs no repair.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::PathBuf;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{Redraw, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    ///
    /// // A path above the worktree root opens nothing and reports its refusal.
    /// assert_eq!(session.open_path(PathBuf::from("../outside.rs")), Redraw::Needed);
    /// assert!(session.message().is_some());
    /// ```
    pub fn open_path(&mut self, path: PathBuf) -> Redraw {
        match self.requested_path(&path) {
            Ok(path) if self.holds_input() => self.hold_input(HeldInput::Open(path)),
            Ok(path) => self.open_now(path, None),
            Err(redraw) => redraw,
        }
    }

    /// Turns one path into a request path, or reports the refusal.
    fn requested_path(&mut self, path: &Path) -> Result<FilePath, Redraw> {
        self.file_path(path)
            .map_err(|error| self.refuse_open(path, &error))
    }

    /// Opens the path of `:e`. Every message names it as the user typed it.
    fn open_typed(&mut self, typed: PathBuf, syntax: PathSyntax) -> Redraw {
        let expanded = match self.command_path(syntax, &typed, "open") {
            Ok(path) => path,
            Err(redraw) => return redraw,
        };
        let path = match self.file_path(&expanded) {
            Ok(path) => path,
            Err(error) => return self.refuse_open(&typed, &error),
        };
        let window = self.windows.focused_window();
        self.start_open(
            path,
            OpenTarget::Window {
                window,
                position: None,
                typed: Some(typed),
            },
        )
    }

    fn refuse_open(&mut self, shown: &Path, error: &str) -> Redraw {
        self.set_message(
            format!("cannot open {}: {error}", shown.display()),
            MessageLevel::Error,
        );
        Redraw::Needed
    }

    /// Takes the file request that the event loop must submit.
    ///
    /// The session never runs the request itself, so the event loop stays free
    /// from filesystem work.
    pub fn take_file_request(&mut self) -> Option<FileRequest> {
        self.file_outbox.take()
    }

    /// Returns the analysis job that the visible text needs, if any.
    ///
    /// The session never parses, so the event loop hands the job to the bounded
    /// worker service. Each job carries the identity of its source, and
    /// [`Session::apply_analysis_result`] rejects an obsolete result. A text
    /// that no language adapter serves needs no job and renders plain text. See
    /// `docs/language-services.md`.
    ///
    /// An open picker covers the complete terminal, so its preview comes before
    /// the buffer below it. Both share one worker slot, so this transition
    /// starts no second job while the job that it already asked for still runs.
    pub fn take_analysis_request(&mut self) -> Option<AnalysisRequest> {
        self.take_preview_analysis_request()
            .or_else(|| self.take_buffer_analysis_request())
    }

    /// Returns the analysis job of the picker preview, if it needs one.
    ///
    /// The preview text is loose text, not a buffer, so the job carries the
    /// [`PreviewKey`] of the selected row as its identity. A preview of a file
    /// that no adapter serves answers no span at all, which paints plain text
    /// and asks for no further job.
    fn take_preview_analysis_request(&mut self) -> Option<AnalysisRequest> {
        let key = self.picker.as_ref()?.highlight_wanted()?.clone();
        let Ok(adapter) = self.languages.adapter(key.path()) else {
            // The empty answer paints exactly what the preview already paints,
            // so the frame needs no redraw.
            let _ = self.picker.as_mut()?.apply_highlight(&key, Vec::new());
            return None;
        };
        let target = AnalysisTarget::Preview(key);
        if self.analysis_pending.as_ref() == Some(&target) {
            return None;
        }
        let source = self.picker.as_ref()?.preview_source()?;
        self.analysis_pending = Some(target.clone());
        Some(AnalysisRequest {
            target,
            adapter,
            // The preview is one region of one file and never an edit history,
            // so it reuses no tree and carries the first revision.
            input: AnalysisInput::new(BufferRevision::default(), Arc::from(source)),
            highlighter: Arc::clone(&self.highlighter),
        })
    }

    /// Returns the analysis job that the active buffer needs, if any.
    ///
    /// A buffer without a path, or without an adapter, needs no job and renders
    /// plain text.
    ///
    /// A running preview highlight holds the shared slot until it answers. The
    /// two kinds submit through one slot, and a submission cancels the job that
    /// held it, so a buffer job started here would cancel the preview job that
    /// [`Session::take_preview_analysis_request`] is still waiting for. That
    /// preview would then ask again, cancel this job in turn, and neither kind
    /// would ever finish. The preview covers the buffer while it runs, so it
    /// keeps the slot and the buffer job follows it.
    fn take_buffer_analysis_request(&mut self) -> Option<AnalysisRequest> {
        if matches!(self.analysis_pending, Some(AnalysisTarget::Preview(_))) {
            return None;
        }
        let buffer = self.active;
        let file = self.buffers.get(buffer)?;
        let adapter = self.languages.adapter(file.path()?).ok()?;
        let revision = file.text().revision();
        let target = AnalysisTarget::Buffer { buffer, revision };
        if self.analysis_pending.as_ref() == Some(&target) {
            return None;
        }
        let entry = self.analysis.entry(buffer).or_default();
        if entry
            .syntax
            .analysis()
            .is_some_and(|analysis| analysis.revision() == revision)
        {
            return None;
        }
        let mut input = AnalysisInput::new(revision, Arc::from(file.text().to_string()));
        if let Some((reuse_version, tree)) = &entry.reuse
            && *reuse_version == revision
        {
            input = input.reusing(tree.clone());
        }
        self.analysis_pending = Some(target.clone());
        Some(AnalysisRequest {
            target,
            adapter,
            input,
            highlighter: Arc::clone(&self.highlighter),
        })
    }

    /// Publishes one completed analysis behind the identity gate of its source.
    ///
    /// A result for an obsolete buffer version, and a result for a picker row
    /// that the reader already left, both change nothing and enter no cache. A
    /// typed failure renders plain text and keeps the buffer editable.
    ///
    /// Neither outcome reaches the message line, because highlighting is
    /// decoration. Both therefore reach the editor log, so a user reads why one
    /// file lost its highlighting. See `docs/responsiveness.md`.
    #[must_use]
    pub fn apply_analysis_result(&mut self, result: AnalysisResult) -> Redraw {
        self.analysis_pending = None;
        match result.target {
            AnalysisTarget::Buffer { buffer, .. } => {
                self.publish_buffer_analysis(buffer, result.outcome)
            }
            AnalysisTarget::Preview(key) => self.publish_preview_highlight(&key, result.outcome),
        }
    }

    /// Publishes one completed buffer analysis behind the buffer-version gate.
    fn publish_buffer_analysis(
        &mut self,
        buffer: BufferId,
        outcome: Result<Analysis, AnalysisError>,
    ) -> Redraw {
        let Some(file) = self.buffers.get(buffer) else {
            // The buffer left the list while the job ran.
            return Redraw::Skipped;
        };
        let current = file.text().revision();
        let analysis = match outcome {
            Ok(analysis) => analysis,
            Err(error) => {
                self.record_job(
                    JOB_ANALYSIS,
                    MessageLevel::Warning,
                    &format!("failed: {error}"),
                );
                return Redraw::Skipped;
            }
        };
        let Some(entry) = self.analysis.get_mut(&buffer) else {
            debug_assert!(
                false,
                "the session creates the entry when it builds the job"
            );
            return Redraw::Skipped;
        };
        if entry.syntax.accept(current, analysis) == Publication::Rejected {
            self.record_job(JOB_ANALYSIS, MessageLevel::Info, JOB_OBSOLETE);
            return Redraw::Skipped;
        }
        entry.reuse = entry
            .syntax
            .analysis()
            .map(|accepted| (current, accepted.tree().clone()));
        Redraw::Needed
    }

    /// Publishes the spans of one preview highlight behind its key gate.
    ///
    /// A failed analysis answers no span, so the preview paints plain text and
    /// asks for no further job. The log names the outcome instead, because a
    /// preview highlight is decoration.
    fn publish_preview_highlight(
        &mut self,
        key: &PreviewKey,
        outcome: Result<Analysis, AnalysisError>,
    ) -> Redraw {
        let spans = match outcome {
            Ok(analysis) => analysis.highlights().to_vec(),
            Err(error) => {
                self.record_job(
                    JOB_ANALYSIS,
                    MessageLevel::Warning,
                    &format!("failed: {error}"),
                );
                Vec::new()
            }
        };
        let Some(picker) = self.picker.as_mut() else {
            // The reader closed the overlay that asked for the highlight.
            return Redraw::Skipped;
        };
        picker.apply_highlight(key, spans)
    }

    /// Reports that one analysis job produced no result.
    ///
    /// The buffer keeps its previous spans, and the next transition asks for the
    /// job again.
    pub fn abandon_analysis_request(&mut self) {
        self.analysis_pending = None;
    }

    /// Takes the language request that the event loop must send.
    ///
    /// The session never speaks the protocol, so the event loop hands the
    /// request to the language services. A buffer that needs a fresh open comes
    /// first, and its request carries the exact text of the current buffer
    /// version. See `docs/language-services.md`.
    pub fn take_language_request(&mut self) -> Option<LanguageRequest> {
        while let Some(buffer) = self.language.take() {
            if let Some(request) = self.open_request(buffer) {
                return Some(request);
            }
        }
        self.language.take_queued()
    }

    /// Reports how the language services answered one dispatched request.
    ///
    /// The services assign the identity of a query, and the session records it
    /// so a later answer reaches the question that asked for it. A refused
    /// synchronization can leave one server copy behind the buffer, so the
    /// answer names the request that it belongs to.
    #[must_use]
    pub fn apply_language_dispatch(
        &mut self,
        request: &LanguageRequest,
        result: Result<Vec<AcceptedQuery>, LspError>,
    ) -> Redraw {
        match result {
            Ok(accepted) => {
                if request.kind() != LanguageRequestKind::Query {
                    return Redraw::Skipped;
                }
                let Some(pending) = self.language.pending.as_mut() else {
                    return Redraw::Skipped;
                };
                debug_assert!(
                    !accepted.is_empty(),
                    "the language services name the identity of every accepted question"
                );
                pending.accept(accepted);
                Redraw::Skipped
            }
            Err(error) => {
                let redraw = self.report_language_error(&error);
                match request.kind() {
                    LanguageRequestKind::Query => self.refuse_question(&error).or(redraw),
                    LanguageRequestKind::Synchronization => {
                        self.repair_document(request, &error).or(redraw)
                    }
                }
            }
        }
    }

    /// Opens one document again after a running session dropped its request.
    ///
    /// The session holds a copy of that document, and the dropped request
    /// leaves that copy behind the buffer. A drifted copy answers with
    /// diagnostics on the wrong lines, and it computes an edit against text
    /// that the buffer no longer holds. The fresh open carries the complete
    /// text of the current buffer version, and it supersedes every queued
    /// change of that buffer.
    ///
    /// Every other refusal names a state where no session holds a copy, so
    /// nothing drifted and nothing opens again. See
    /// `docs/language-services.md`.
    fn repair_document(&mut self, request: &LanguageRequest, error: &LspError) -> Redraw {
        if LanguageRefusal::of(error) == LanguageRefusal::NoCopyHeld {
            return Redraw::Skipped;
        }
        let Some(buffer) = request.buffer() else {
            // A close names one path that no buffer holds any longer, so no
            // fresh open repairs that copy.
            return Redraw::Skipped;
        };
        self.language.mark_resync(buffer);
        self.set_message(
            "the language server queue is full; the editor opens the buffer again",
            MessageLevel::Warning,
        );
        Redraw::Needed
    }

    /// Applies one typed result of the language services.
    ///
    /// Every result passes the buffer-revision gate before it changes visible
    /// state, so an obsolete answer never reaches the screen.
    #[must_use]
    pub fn apply_language_event(&mut self, event: LanguageEvent) -> Redraw {
        let server = event.server;
        match event.outcome {
            LanguageOutcome::Diagnostics(set) => self.publish_diagnostics(server, set),
            LanguageOutcome::Progress(report) => {
                self.notifications
                    .report(server, &report, self.clock, self.settings.notifications)
            }
            LanguageOutcome::Definition {
                request,
                revision,
                locations,
            } => self.answer_query(
                server,
                request,
                Some(revision),
                Answer::Definition(locations),
            ),
            LanguageOutcome::Hover {
                request,
                revision,
                markup,
            } => self.answer_query(
                server,
                request,
                Some(revision),
                markup.map_or(Answer::Empty, Answer::Hover),
            ),
            LanguageOutcome::Formatting { request, edits } => {
                self.answer_query(server, request, None, Answer::Formatting(edits))
            }
            LanguageOutcome::Failed {
                request: Some(request),
                error,
            } => self.end_failed_question(server, request, &error),
            // A session failure carries no request, so every question that the
            // failed server took loses its answer.
            LanguageOutcome::Failed {
                request: None,
                error,
            } => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Error, &format!("failed: {error}"));
                let redraw = self.abandon_server(server);
                self.report_language_error(&error).or(redraw)
            }
            LanguageOutcome::Refused { error } => {
                self.record_server(server, MessageLevel::Warning, &format!("failed: {error}"));
                self.report_language_error(&error)
            }
            // Neovim shows nothing for a failed pull, so the log holds it
            // (D-007).
            LanguageOutcome::PullFailed { error } => {
                self.record_server(server, MessageLevel::Warning, &format!("failed: {error}"));
                Redraw::Skipped
            }
            LanguageOutcome::Load(load) => self.apply_server_load(server, load),
            LanguageOutcome::Unavailable => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Info, "is not installed");
                let redraw = self.report_language_notice(LanguageNotice::NotInstalled);
                self.abandon_missing_server(server).or(redraw)
            }
            LanguageOutcome::Restarted => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Warning, "restarted");
                self.reopen_documents()
            }
            LanguageOutcome::Stopped => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Info, "stopped");
                let redraw = self.report_language_notice(LanguageNotice::Stopped);
                self.abandon_server(server).or(redraw)
            }
            LanguageOutcome::Reported(report) => self.record_server_report(server, &report),
        }
    }

    /// Records one report about the server process in the editor log.
    ///
    /// The report changes no visible state, so it needs no redraw. The message
    /// line reports exactly what it reports without the log. See
    /// `docs/windows.md`.
    fn record_server_report(&mut self, server: LanguageServerId, report: &ServerReport) -> Redraw {
        match report {
            ServerReport::Started => self.record_server(server, MessageLevel::Info, "started"),
            // A healthy server writes notes while it runs, so its text is no
            // failure by itself. The lifecycle entry beside it carries the
            // severity of the state.
            ServerReport::Output(text) => self.record_server(server, MessageLevel::Info, text),
            ServerReport::OutputBound => self.record_server(
                server,
                MessageLevel::Warning,
                "wrote more than the editor records; the log holds no further output of this attempt",
            ),
            ServerReport::CleanupFailed(error) => {
                self.record_server(server, MessageLevel::Warning, &error.to_string())
            }
        }
        Redraw::Skipped
    }

    /// Records one language-server entry in the editor log.
    ///
    /// The entry names the adapter and the server, because one language runs
    /// several servers and a reader must know which server made the report.
    fn record_server(&mut self, server: LanguageServerId, level: MessageLevel, text: &str) {
        self.log.record(
            self.clock,
            LogSource::LanguageServer,
            level,
            &format!("{}/{} {text}", server.adapter(), server.server()),
        );
    }

    /// Writes one warning of the host into the editor log.
    pub(super) fn record_warning(&mut self, message: &str) {
        self.log.record(
            self.clock,
            LogSource::MessageLine,
            MessageLevel::Warning,
            message,
        );
    }

    /// Records the outcome of one background job in the editor log.
    ///
    /// The job reached no message line, so the log is the one place that holds
    /// the outcome. The entry names the job first and the outcome second, and
    /// it stays one line. See `docs/responsiveness.md`.
    pub(super) fn record_job(&mut self, job: &str, level: MessageLevel, outcome: &str) {
        self.log.record(
            self.clock,
            LogSource::BackgroundJob,
            level,
            &format!("{job} {outcome}"),
        );
    }

    /// Returns the open request of one buffer, with its exact current text.
    fn open_request(&self, buffer: BufferId) -> Option<LanguageRequest> {
        let file = self.buffers.get(buffer)?;
        let path = self.document_path(buffer)?;
        let text = file.text();
        Some(LanguageRequest::Open {
            buffer,
            path,
            revision: text.revision(),
            text: Arc::from(text.to_string()),
        })
    }

    /// Queues one language request for the event loop.
    ///
    /// A full outbox means the event loop stopped draining it. Every server
    /// copy is then unreliable, so the session opens every document again
    /// instead of sending a change that describes text the server never
    /// received.
    fn queue_language(&mut self, request: LanguageRequest) {
        if self.language.queue(request) {
            return;
        }
        debug_assert!(
            false,
            "the event loop drains the language outbox after every step"
        );
        self.language.resync_all(self.buffers.ids());
    }

    /// Opens every document again after the server restarted.
    ///
    /// The new server holds no document, so every published diagnostic belongs
    /// to a server that no longer runs.
    fn reopen_documents(&mut self) -> Redraw {
        self.language.resync_all(self.buffers.ids());
        self.language.clear_diagnostics();
        let redraw = self.abandon_query();
        self.set_message(
            "the language server restarted; the editor opened its buffers again",
            MessageLevel::Warning,
        );
        redraw.or(Redraw::Needed)
    }

    /// Reports one normal language-service state exactly once.
    fn report_language_notice(&mut self, notice: LanguageNotice) -> Redraw {
        if !self.language.report(notice) {
            return Redraw::Skipped;
        }
        // A normal state never takes the message line from a warning or an
        // error, and a missing server never takes it from the report of a
        // save. The log alone holds the state then.
        let missing = matches!(
            notice,
            LanguageNotice::NoServer | LanguageNotice::NotInstalled
        );
        if self.message.as_ref().is_some_and(|shown| {
            shown.level != MessageLevel::Info || (missing && shown.save_report)
        }) {
            self.log.record(
                self.clock,
                LogSource::MessageLine,
                MessageLevel::Info,
                notice.message(),
            );
            return Redraw::Skipped;
        }
        self.set_message(notice.message(), MessageLevel::Info);
        Redraw::Needed
    }

    /// Reports one language-service failure on the message line.
    ///
    /// A normal state reaches the line once. Every other failure is a transient
    /// warning, and the buffer stays editable in both cases.
    fn report_language_error(&mut self, error: &LspError) -> Redraw {
        match LanguageNotice::of(error) {
            Some(notice) => self.report_language_notice(notice),
            None => {
                self.set_message(error.to_string(), MessageLevel::Warning);
                Redraw::Needed
            }
        }
    }

    /// Releases the waiting question and completes a save that waited for it.
    ///
    /// A save must never depend on a language server, so a lost formatter
    /// answer still writes the buffer content that the user typed.
    fn abandon_query(&mut self) -> Redraw {
        let Some(pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        self.release_query(&pending)
    }

    /// Releases one question without applying an answer.
    ///
    /// A released format question describes a buffer version that the user
    /// already left, or a server that reported its own state once. The save
    /// therefore reports its own result alone.
    fn release_query(&mut self, pending: &PendingQuery) -> Redraw {
        match pending.purpose {
            QueryPurpose::FormatBeforeSave(save) => {
                self.finish_format(pending.origin.buffer, save, None, FormatBeforeSave::Silent)
            }
            QueryPurpose::Definition | QueryPurpose::Hover => Redraw::Skipped,
        }
    }

    /// Records one answer of one server for the question that the editor asked.
    ///
    /// The merge runs as soon as every server that took the question answered.
    /// An answer of an obsolete buffer version releases the complete question,
    /// because the buffer that every server described no longer exists.
    fn answer_query(
        &mut self,
        server: LanguageServerId,
        request: LanguageRequestId,
        revision: Option<BufferRevision>,
        answer: Answer,
    ) -> Redraw {
        let Some(mut pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        if !pending.owns(server, request) {
            // The answer belongs to a question that the editor already
            // released, so it changes nothing.
            self.language.pending = Some(pending);
            return Redraw::Skipped;
        }
        if revision.is_some_and(|revision| !self.answers_current_buffer(pending.origin, revision)) {
            return self.release_query(&pending);
        }
        let state = pending.resolve(server, request, answer);
        self.settle_query(pending, state)
    }

    /// Releases every answer that one server still owes.
    ///
    /// A missing server, a stopped session, and a session failure carry no
    /// request identity. The question therefore continues with the servers that
    /// still run, and it never waits for a server that no longer answers.
    fn abandon_server(&mut self, server: LanguageServerId) -> Redraw {
        let Some(mut pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        let state = pending.abandon(server);
        self.settle_query(pending, state)
    }

    /// Applies one question whose servers all answered, or keeps it waiting.
    fn settle_query(&mut self, pending: PendingQuery, state: QueryState) -> Redraw {
        match state {
            QueryState::Waiting => {
                self.language.pending = Some(pending);
                Redraw::Skipped
            }
            QueryState::Complete => self.complete_query(&pending),
        }
    }

    /// Applies the merged answer of one completed question.
    fn complete_query(&mut self, pending: &PendingQuery) -> Redraw {
        match pending.purpose {
            // The answer acts on the place that asked, so a focus, buffer, or
            // text change drops it.
            QueryPurpose::Definition | QueryPurpose::Hover if !self.still_asks(pending.origin) => {
                Redraw::Skipped
            }
            QueryPurpose::Definition => self.follow_definition(pending),
            QueryPurpose::Hover => self.show_hover(pending),
            QueryPurpose::FormatBeforeSave(save) => {
                let (redraw, format) = match pending.formatting() {
                    Some(edits) => (
                        self.apply_format_edits(pending.origin.buffer, edits),
                        FormatBeforeSave::Silent,
                    ),
                    // A save must never depend on a language server, so a lost
                    // formatter answer still writes the buffer content. The
                    // save report names that the file holds that content.
                    None => (Redraw::Skipped, FormatBeforeSave::Failed),
                };
                self.finish_format(pending.origin.buffer, save, None, format)
                    .or(redraw)
            }
        }
    }

    /// Reports whether the window and the buffer that asked still hold the
    /// focus, over the same text.
    fn still_asks(&self, origin: Origin) -> bool {
        !self.review_open
            && self.picker.is_none()
            && !self.sidebar_has_focus()
            && self.windows.focused_window() == origin.window
            && self.windows.buffer(origin.window) == Some(origin.buffer)
            && self.answers_current_buffer(origin, origin.revision)
    }

    /// Asks one question about the symbol under the cursor.
    fn ask_at_cursor(&mut self, purpose: QueryPurpose) -> Redraw {
        if self.language.pending.is_some() {
            self.set_message(
                "one language question is already running",
                MessageLevel::Warning,
            );
            return Redraw::Needed;
        }
        let buffer = self.active;
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Redraw::Skipped;
        };
        let Some(path) = self.document_path(buffer) else {
            return self.report_language_notice(LanguageNotice::NoServer);
        };
        let text = file.text();
        let revision = text.revision();
        let position = document_position(text, self.cursor().position(text));
        let origin = Origin {
            buffer,
            window: self.windows.focused_window(),
            revision,
        };
        let query = match purpose {
            QueryPurpose::Definition => LanguageQuery::Definition(position),
            QueryPurpose::Hover => LanguageQuery::Hover(position),
            QueryPurpose::FormatBeforeSave(_) => {
                debug_assert!(false, "a format is not a question about one position");
                return Redraw::Skipped;
            }
        };
        self.language.pending = Some(PendingQuery::new(origin, purpose));
        self.queue_language(LanguageRequest::Query {
            buffer,
            path,
            revision,
            query,
        });
        Redraw::Skipped
    }

    /// Publishes one diagnostic set behind the buffer-version gate.
    ///
    /// Diagnostics are decoration. They change no buffer text, no line mapping,
    /// and no cursor position, and an obsolete set changes nothing at all. The
    /// set replaces the previous set of its own server alone, so a second
    /// server of the same language keeps the diagnostics that it reported.
    fn publish_diagnostics(&mut self, server: LanguageServerId, set: DiagnosticSet) -> Redraw {
        let Some(buffer) = self.buffers.find_path(set.path()) else {
            // The server may describe a file that no buffer holds.
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the path lookup returns a loaded buffer");
            return Redraw::Skipped;
        };
        if !set.is_current(file.text().revision()) {
            return Redraw::Skipped;
        }
        self.language.publish(buffer, server, set);
        Redraw::Needed
    }

    /// Moves the cursor to one definition target, in this buffer or another.
    ///
    /// The merge takes the first non-empty answer in declaration order, so a
    /// second server of the same language answers only while the first one
    /// finds nothing. See `docs/language-services.md`.
    fn follow_definition(&mut self, pending: &PendingQuery) -> Redraw {
        let Some(location) = pending.definition().first() else {
            if self.still_loads(pending) {
                return self.report_loading();
            }
            self.set_message("no definition found", MessageLevel::Warning);
            return Redraw::Needed;
        };
        // The answer names a target, so the cursor leaves the call site. The
        // record runs before both branches move it, so one backward step
        // returns to that call site in this file and in another file alike.
        self.record_jump();
        if self.active_buffer().path() == Some(location.path.as_path()) {
            return self.move_to_position(location.span.start);
        }
        self.open_at(
            location.path.clone(),
            PendingPosition::Document(location.span.start),
        )
    }

    /// Opens one path in the focused window and places the cursor at one
    /// position.
    ///
    /// A definition jump, an accepted picker row, and a step of the jump list
    /// all need this step, so all of them use one path. A buffer that the editor
    /// already holds moves the cursor at once. Every other path needs one file
    /// read, and the recorded jump waits for the completed load.
    fn open_at(&mut self, path: PathBuf, position: PendingPosition) -> Redraw {
        match self.requested_path(&path) {
            Ok(path) => self.open_now(path, Some(position)),
            Err(redraw) => redraw,
        }
    }

    /// Shows the merged hover answer as a float.
    ///
    /// The merge joins the non-empty answers in declaration order, and one
    /// blank row separates the answers of two servers. The float joins the
    /// document of each markdown answer, and one answer of plain text keeps
    /// the whole join as text. See `docs/language-services.md`.
    fn show_hover(&mut self, pending: &PendingQuery) -> Redraw {
        let answers = pending.hover();
        if answers.is_empty() {
            if self.still_loads(pending) {
                return self.report_loading();
            }
            self.set_message("no hover information", MessageLevel::Info);
            return Redraw::Needed;
        }
        self.float = Some(Float::hover(HOVER_TITLE, &answers));
        Redraw::Needed
    }

    /// Applies the accepted formatter edits as one undoable transaction.
    ///
    /// An obsolete answer, a malformed range, and a buffer that already matches
    /// the formatter all leave the buffer as it is. The save follows either way.
    fn apply_format_edits(&mut self, buffer: BufferId, edits: &FormatEdits) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let cursor = self.view_of(buffer).cursor().position(file.text());
        let transaction = match edits.transaction(file.text(), cursor) {
            Ok(Some(transaction)) => transaction,
            // The buffer already matches the formatter.
            Ok(None) => return Redraw::Skipped,
            Err(error) => {
                self.set_message(
                    format!("the formatting answer was discarded: {error}"),
                    MessageLevel::Warning,
                );
                return Redraw::Needed;
            }
        };
        self.commit_to_buffer(buffer, transaction)
    }

    /// Applies one formatted document as one undoable transaction.
    ///
    /// An obsolete answer leaves the buffer as it is, because the user typed
    /// while the formatter ran and the save writes what the user typed.
    fn commit_format(&mut self, buffer: BufferId, document: &FormattedDocument) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let cursor = self.view_of(buffer).cursor().position(file.text());
        let transaction = match document.transaction(file.text(), cursor) {
            Ok(transaction) => transaction,
            // The user typed while the formatter ran, so its answer describes
            // content that the buffer no longer holds.
            Err(FormatterFailure::Obsolete) => return Redraw::Skipped,
            Err(FormatterFailure::NotInstalled | FormatterFailure::Unavailable) => {
                debug_assert!(
                    false,
                    "a transaction of one document fails only for an obsolete buffer version"
                );
                return Redraw::Skipped;
            }
        };
        self.commit_to_buffer(buffer, transaction)
    }

    /// Returns the view of a window that shows one buffer.
    ///
    /// The focused window comes first. A hidden buffer has no window, so it
    /// answers the view of the start of its text.
    fn view_of(&self, buffer: BufferId) -> WindowState {
        std::iter::once(self.windows.focused_window())
            .chain(self.windows.window_ids())
            .find(|window| self.windows.buffer(*window) == Some(buffer))
            .and_then(|window| self.windows.state(window))
            .unwrap_or_else(|| WindowState::new(Viewport::new(NonZeroU16::MIN, NonZeroU16::MIN)))
    }

    /// Commits one transaction to a buffer that need not be active.
    fn commit_to_buffer(&mut self, buffer: BufferId, transaction: EditTransaction) -> Redraw {
        let change = |editing: &mut EditingState,
                      context: &mut EditContext<'_>,
                      window: &mut WindowState| {
            editing.apply_transaction(context, window, transaction)
        };
        let outcome = if buffer == self.active {
            let outcome = self.edit(change);
            self.sync_context();
            outcome
        } else {
            // No window made this change, so each one follows its lines.
            let mut state = self.view_of(buffer);
            self.edit_buffer(buffer, None, &mut EditingState::new(), &mut state, change)
        };
        self.report(outcome)
    }

    /// Reports whether one answer still describes the current buffer version.
    fn answers_current_buffer(&self, origin: Origin, revision: BufferRevision) -> bool {
        if origin.revision != revision {
            return false;
        }
        self.buffers
            .get(origin.buffer)
            .is_some_and(|file| file.text().revision() == revision)
    }

    /// Moves the cursor to one jump target of the active buffer.
    fn move_to_target(&mut self, position: PendingPosition) -> Redraw {
        match position {
            PendingPosition::Document(position) => self.move_to_position(position),
            PendingPosition::Recorded { line, column } => self.move_to_recorded(line, column),
        }
    }

    /// Places the cursor at one protocol position of the active buffer.
    fn move_to_position(&mut self, position: DocumentPosition) -> Redraw {
        let Some(active) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Redraw::Skipped;
        };
        let text = active.text();
        let Ok(target) = buffer_position(position, text) else {
            self.set_message(OUTSIDE_BUFFER_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        };
        let line = text.char_to_line(target).get();
        let column = text.char_to_column(target).get();
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Places the cursor at one recorded line and column of the active buffer.
    ///
    /// The position comes from an earlier moment of the same text, so an edit
    /// may have removed the line that it names. [`Session::place_cursor`] clamps
    /// through the editor, so a line past the end of the buffer lands on the
    /// last line and the column lands inside that line. The editor therefore
    /// adjusts no recorded position while the user types, and the edit path
    /// stays free of that work. See `docs/windows.md`.
    fn move_to_recorded(&mut self, line: usize, column: usize) -> Redraw {
        self.place_cursor(line, column);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Returns the entry that names the position of the cursor now.
    ///
    /// The entry carries the display path beside the buffer identity, so a step
    /// back into a buffer that the editor has dropped reopens its file.
    fn jump_entry(&self) -> JumpEntry {
        let cursor = self.cursor();
        let path = self
            .buffers
            .get(self.active)
            .and_then(FileBuffer::path)
            .map(Path::to_path_buf);
        JumpEntry::new(
            self.active,
            path,
            cursor.line().get(),
            cursor.column().get(),
        )
    }

    /// Records the position that the cursor holds now in the focused window.
    ///
    /// Every jump records its starting position *before* it moves the cursor. A
    /// record after the move would store the destination, and the backward step
    /// would then move nothing. The list belongs to the window, so a focus move
    /// never carries a recorded position into another window. See
    /// `docs/windows.md`.
    pub(super) fn record_jump(&mut self) {
        let entry = self.jump_entry();
        let window = self.windows.focused_window();
        let Some(jumps) = self.windows.jumps_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        jumps.push(entry);
    }

    /// Walks one entry through the jump list of the focused window.
    ///
    /// A backward step from the newest position records the current position
    /// first, so the matching forward step returns to it. Both ends of the list
    /// report themselves instead of moving the cursor.
    fn jump(&mut self, direction: JumpDirection) -> Redraw {
        let current = self.jump_entry();
        let window = self.windows.focused_window();
        let Some(jumps) = self.windows.jumps_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return Redraw::Skipped;
        };
        let step = jumps.step(direction, current);
        match step {
            JumpStep::Moved(entry) => self.follow_jump_entry(&entry),
            JumpStep::AtOldest => {
                self.set_message(OLDEST_JUMP_NOTE, MessageLevel::Info);
                Redraw::Needed
            }
            JumpStep::AtNewest => {
                self.set_message(NEWEST_JUMP_NOTE, MessageLevel::Info);
                Redraw::Needed
            }
        }
    }

    /// Moves the cursor to one recorded position of the jump list.
    ///
    /// A buffer identity never returns after its buffer is gone, so a recorded
    /// identity either names the same buffer or names none. A loaded buffer
    /// therefore moves the cursor at once, and the focused window shows it first
    /// when it holds other text. A buffer that the editor dropped reopens
    /// through its recorded path, and a dropped buffer without a file reports
    /// that the position is unreachable.
    fn follow_jump_entry(&mut self, entry: &JumpEntry) -> Redraw {
        let line = entry.line();
        let column = entry.column();
        if self.buffers.get(entry.buffer()).is_some() {
            let shown = if entry.buffer() == self.active {
                Redraw::Skipped
            } else {
                self.switch_to(entry.buffer())
            };
            return self.move_to_recorded(line, column).or(shown);
        }
        let Some(path) = entry.path() else {
            self.set_message(UNLOADED_JUMP_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        };
        self.open_at(
            path.to_path_buf(),
            PendingPosition::Recorded { line, column },
        )
        .or(Redraw::Needed)
    }

    /// Moves the cursor to the next or the previous diagnostic of the buffer.
    ///
    /// The diagnostics ascend by position, so the jump is deterministic. It
    /// wraps at both ends, and an empty set moves no cursor.
    fn jump_diagnostic(&mut self, jump: DiagnosticJump) -> Redraw {
        let Some(cursor) = self.cursor_position() else {
            return Redraw::Skipped;
        };
        let target = jump_target(self.language.diagnostics(self.active), cursor, jump);
        let Some(target) = target else {
            self.set_message(NO_DIAGNOSTIC_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        };
        self.move_to_position(target)
    }

    /// Shows the diagnostics at the cursor position as a float.
    fn show_diagnostic_float(&mut self) -> Redraw {
        let Some(cursor) = self.cursor_position() else {
            return Redraw::Skipped;
        };
        let found: Vec<&Diagnostic> = self
            .language
            .diagnostics(self.active)
            .iter()
            .filter(|diagnostic| diagnostic.span.contains(cursor))
            .collect();
        if found.is_empty() {
            self.set_message(NO_DIAGNOSTIC_AT_CURSOR_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        }
        // The float names the producer of each diagnostic only while this
        // buffer carries more than one producer name. The state reads the
        // complete buffer, so a name never appears or disappears as the cursor
        // moves between two positions.
        let naming = self.language.diagnostic_naming(self.active);
        self.float = Some(Float::diagnostics(DIAGNOSTIC_TITLE, &found, naming));
        Redraw::Needed
    }

    /// Returns the protocol position of the cursor in the active buffer.
    fn cursor_position(&self) -> Option<DocumentPosition> {
        let text = self.buffers.get(self.active)?.text();
        Some(document_position(text, self.cursor().position(text)))
    }

    /// Returns the format-on-save state of one buffer.
    fn format_on_save(&self, buffer: BufferId) -> FormatOnSave {
        let default = FormatOnSave::from_setting(self.settings.files.format_on_save);
        self.language.format_on_save(buffer, default)
    }

    /// Toggles format-on-save for the active buffer and reports the new state.
    ///
    /// The toggle is per buffer, so it changes no other buffer and no default.
    /// A buffer that no formatter can format keeps its state and reports the
    /// missing formatter, because a toggle there would change nothing that a
    /// save can perform.
    fn toggle_format_on_save(&mut self) -> Redraw {
        let buffer = self.active;
        if self.buffer_formatter(buffer).is_none() {
            self.set_message(NO_FORMATTER_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        }
        let next = self.format_on_save(buffer).toggled();
        self.language.set_format_on_save(buffer, next);
        self.set_message(next.message(), MessageLevel::Info);
        Redraw::Needed
    }

    /// Closes the open float and reports whether one was open.
    fn close_float(&mut self) -> Redraw {
        if self.float.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Reports whether the file-tree sidebar owns the keys.
    fn sidebar_has_focus(&self) -> bool {
        self.tree_region
            .is_some_and(|id| self.windows.focused_region() == id)
    }

    /// Shows the file-tree sidebar and returns its region.
    ///
    /// The sidebar keeps one identity for the complete session, so hiding and
    /// showing it never builds a second region. Returns `None` when the window
    /// tree cannot issue a region identity.
    fn show_sidebar(&mut self) -> Option<WindowId> {
        if !self.presentation.file_sidebar_embedded() {
            return None;
        }
        match self.tree_region {
            Some(id) => {
                self.windows.set_sidebar_visible(SidebarSide::Right, true);
                Some(id)
            }
            None => {
                let id = self.windows.open_sidebar(
                    SidebarSide::Right,
                    self.settings.windows.file_tree_width_cells,
                )?;
                self.tree_region = Some(id);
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
    fn reveal_active_file(&mut self) -> Redraw {
        let path = self.active_buffer().path().map(Path::to_path_buf);
        let region = self.show_sidebar();
        match path {
            Some(path) => self.tree.reveal(&path),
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
    fn apply_tree_command(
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
            Command::MoveDown => self.tree.move_selection(TreeMotion::Down(repeat)),
            Command::MoveUp => self.tree.move_selection(TreeMotion::Up(repeat)),
            Command::MoveHalfPageDown => {
                let rows = self.tree_viewport().map_or(1, Viewport::half_page_rows);
                self.tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveHalfPageUp => {
                let rows = self.tree_viewport().map_or(1, Viewport::half_page_rows);
                self.tree
                    .move_selection(TreeMotion::Up(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageDown => {
                let rows = self.tree_viewport().map_or(1, Viewport::full_page_rows);
                self.tree
                    .move_selection(TreeMotion::Down(rows.saturating_mul(repeat)));
            }
            Command::MoveFullPageUp => {
                let rows = self.tree_viewport().map_or(1, Viewport::full_page_rows);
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
            Command::SearchNext => return self.select_tree_match(SearchDirection::Forward),
            Command::SearchPrevious => return self.select_tree_match(SearchDirection::Backward),
            // `Esc` and `Ctrl-C` cancel the sidebar work of the user, so
            // they end the search and release the held entry together.
            Command::EndSearch => {
                self.tree.end_search();
                self.tree.release_hold();
            }
            Command::TreeSelectParent => self.tree.select_parent(),
            Command::TreeToggleEntry => self.tree.toggle_selected(),
            Command::TreeCollapseEntry => self.tree.collapse_selected(),
            Command::TreeExpandEntry => return self.expand_selected_entry(),
            Command::TreeRefresh => self.tree.refresh_all(),
            Command::TreeToggleHidden => self.tree.toggle_hidden(),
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
                let staged = self.tree.stage_paste();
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
    fn open_selected_entry(&mut self) -> Redraw {
        let selected = self.tree.open_selected();
        self.open_tree_selection(selected)
    }

    /// Expands the selected directory, or opens the selected file.
    ///
    /// `l` reaches this entry point. An already expanded directory stays open.
    /// See `docs/input-actions.md`.
    fn expand_selected_entry(&mut self) -> Redraw {
        let selected = self.tree.expand_selected();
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
        match self.tree.hold(mode) {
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
        let entries = match self.tree.delete_selection() {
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
    fn run_tree_prompt(&mut self, prompt: TreePrompt, text: &str) -> Redraw {
        match prompt {
            TreePrompt::Search => {
                self.tree.start_search(text);
                Redraw::Needed
            }
            TreePrompt::AddFile => {
                let staged = self.tree.stage_create(text, EntryKind::File);
                self.start_tree_mutation(staged)
            }
            TreePrompt::AddDirectory => {
                let staged = self.tree.stage_create(text, EntryKind::Directory);
                self.start_tree_mutation(staged)
            }
            TreePrompt::Rename => {
                let staged = self.tree.stage_rename(text);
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
        self.tree.take_request()
    }

    /// Opens the review of the two halves of the worktree.
    ///
    /// The session captures both halves through the bounded process service, so
    /// the review opens at once and fills as the captures resolve. A review
    /// that a reader closed earlier keeps its read marks, and the captures
    /// reload into it. See `docs/diff-view.md`.
    fn open_review(&mut self) -> Redraw {
        self.review_open = true;
        if let Some(review) = self.review.as_mut() {
            review.set_height_rows(review_body_rows(self.area, self.presentation));
        }
        self.request_diff_captures();
        self.sync_context();
        Redraw::Needed
    }

    /// Leaves the review and gives the frame back to the window tree.
    ///
    /// The window tree, every viewport, and every buffer stay exactly as they
    /// were, because the review drew over them and changed none of them. The
    /// surface itself survives, so a later review keeps the read marks.
    fn close_review(&mut self) -> Redraw {
        self.review_open = false;
        self.sync_context();
        Redraw::Needed
    }

    /// Captures the worktree again while the review stays open.
    ///
    /// The captures carry the read marks and the selection forward, because a
    /// reload relocates both onto the later candidate. A hunk that the change
    /// did not touch therefore stays read.
    ///
    /// The call queues nothing while the review holds captures that have not
    /// resolved, so a burst of changes never grows the outbox.
    fn refresh_review(&mut self) -> Redraw {
        if !self.review_open || !self.diff_outbox.is_empty() {
            return Redraw::Skipped;
        }
        self.request_diff_captures();
        Redraw::Skipped
    }

    /// Queues the two captures that the review shows.
    fn request_diff_captures(&mut self) {
        let root = Arc::clone(&self.root);
        for (section, comparison) in [
            (ChangeSection::Staged, DiffComparison::HeadToIndex),
            (ChangeSection::Unstaged, DiffComparison::IndexToWorktree),
        ] {
            self.diff_outbox.push_back((
                section,
                WorktreeDiffRequest::new(Arc::clone(&root), comparison, DiffTarget::Worktree),
            ));
        }
    }

    /// Applies one review command to the open review.
    fn apply_review_command(&mut self, command: Command, count: Option<NonZeroU32>) -> Redraw {
        if command == Command::RefreshReview {
            // The reader asked, so the capture runs even while one waits.
            self.diff_outbox.clear();
            self.request_diff_captures();
            return Redraw::Needed;
        }
        let Some(review) = self.review.as_mut() else {
            // The captures have not resolved yet, so the review holds nothing
            // to walk. Leaving it still works, because the session owns that.
            return if command == Command::CloseReview {
                self.close_review()
            } else {
                Redraw::Skipped
            };
        };
        match review.apply(command, count) {
            ReviewOutcome::Unchanged | ReviewOutcome::Unhandled => Redraw::Skipped,
            ReviewOutcome::Changed => Redraw::Needed,
            ReviewOutcome::Close => self.close_review(),
            ReviewOutcome::OpenFile { path, line } => {
                let closed = self.close_review();
                // The jump records itself, so `Ctrl-O` returns to where the
                // reader stood before the review opened the file.
                self.record_jump();
                // The file opens in the focused editor window. A reader who
                // opened the review from the file tree left the keys there, so
                // the jump moves them to the window that shows the file.
                let window = self.windows.focused_window();
                self.windows.focus_region(window);
                // The review names a one-based line and the document position
                // counts from zero.
                let position = DocumentPosition::new(line.saturating_sub(1), 0);
                let target = self.root.as_path().join(path.as_path());
                let opened = self.open_at(target, PendingPosition::Document(position));
                self.sync_context();
                opened.or(closed)
            }
        }
    }

    /// Takes the diff capture that the bounded process service must run.
    ///
    /// The session never runs `git` itself, so every capture leaves the session
    /// as a request and returns as one candidate. See `docs/git.md`.
    pub(super) fn take_diff_request(&mut self) -> Option<(ChangeSection, WorktreeDiffRequest)> {
        self.diff_outbox.pop_front()
    }

    /// Applies one finished diff capture as one state transition.
    ///
    /// One capture takes more than one command, so a step that needs a further
    /// command returns to the outbox instead of publishing. A refused capture
    /// reaches the message line once and leaves a usable editor.
    #[must_use]
    pub(super) fn apply_diff_result(
        &mut self,
        section: ChangeSection,
        result: Result<WorktreeDiffRead, WorktreeDiffFailure>,
    ) -> Redraw {
        let failure = match result {
            Ok(WorktreeDiffRead::Pending(request)) => {
                self.diff_outbox.push_back((section, *request));
                return Redraw::Skipped;
            }
            Ok(WorktreeDiffRead::Published(candidate)) => {
                match self.review.as_mut() {
                    Some(review) => review.reload(section, *candidate),
                    None => {
                        let (staged, unstaged) = match section {
                            ChangeSection::Staged => (Some(*candidate), None),
                            ChangeSection::Unstaged => (None, Some(*candidate)),
                        };
                        self.review = Some(ReviewSurface::new(
                            staged,
                            unstaged,
                            self.settings.diff,
                            self.settings.windows.resize_step_cells,
                            review_body_rows(self.area, self.presentation),
                        ));
                    }
                }
                return Redraw::Needed;
            }
            Err(failure) => failure,
        };
        // A repository without a commit publishes no staged half, which is a
        // normal state and not a failure of the review.
        if failure != WorktreeDiffFailure::BaseUnavailable && !self.diff_reported {
            self.diff_reported = true;
            self.set_message(DIFF_UNAVAILABLE_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        Redraw::Skipped
    }

    /// Reports whether Git status is enabled for this session.
    ///
    /// This is an internal adapter seam for facades with explicit Git policy.
    #[doc(hidden)]
    #[must_use]
    pub fn git_status_enabled(&self) -> bool {
        self.tree.git_status_enabled()
    }

    /// Reports whether a Git status request waits for dispatch.
    ///
    /// This is an internal adapter seam for facades with explicit Git policy.
    #[doc(hidden)]
    #[must_use]
    pub fn git_request_queued(&self) -> bool {
        self.tree.git_request_queued()
    }

    /// Takes the Git status read that the bounded process service must run.
    ///
    /// The session never runs `git` itself, so the command leaves the session
    /// as a request and returns as one snapshot. See `docs/git.md`.
    pub fn take_git_request(&mut self) -> Option<GitStatusRequest> {
        self.tree.take_git_request()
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
        let after_failure = self.tree.take_git_after_failure();
        // A passed bound of one submodule read leaves only that submodule
        // unchecked, and the read continues.
        let result = match (result, after_failure) {
            (Err(GitStatusFailure::Unavailable), Some(read)) => Ok(read),
            (result, _) => result,
        };
        let failure = match result {
            Ok(GitStatusRead::Pending(request)) => {
                self.tree.resume_git_status(request);
                return Redraw::Skipped;
            }
            Ok(GitStatusRead::Published(snapshot)) => match self.tree.apply_git_status(snapshot) {
                GitPublication::Applied => return Redraw::Needed,
                GitPublication::Obsolete => return Redraw::Skipped,
            },
            Err(failure) => failure,
        };
        if failure == GitStatusFailure::CommandMissing && !self.git_reported {
            self.git_reported = true;
            self.set_message(GIT_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        Redraw::Skipped
    }

    /// Takes the formatter run that the bounded process service must run.
    ///
    /// The session never starts the program itself, so the run leaves the
    /// session as a request and returns as one formatted document. See
    /// `docs/language-services.md`.
    pub fn take_format_request(&mut self) -> Option<FormatterRequest> {
        self.language.take_format_request()
    }

    /// Applies one completed run of the external formatter of one buffer.
    ///
    /// A refused submission and a failed program both reach this entry point as
    /// a typed failure. The save that waited for the formatter follows every
    /// path, so no formatter state ever loses the content that the user typed.
    /// The save report names the failure, because the save writes the message
    /// line after this transition.
    #[must_use]
    pub fn apply_format_result(
        &mut self,
        result: Result<Option<FormattedDocument>, FormatterFailure>,
    ) -> Redraw {
        let Some(pending) = self.language.take_format() else {
            // No save waits for this answer, so it changes nothing.
            return Redraw::Skipped;
        };
        let (formatted, format) = match result {
            Ok(Some(document)) => (
                self.commit_format(pending.buffer, &document),
                FormatBeforeSave::Silent,
            ),
            // The buffer already matches its formatter.
            Ok(None) => (Redraw::Skipped, FormatBeforeSave::Silent),
            Err(failure) => {
                // The save report names every other failure, so the log holds
                // the one answer that reaches no message line.
                if matches!(failure, FormatterFailure::Obsolete) {
                    self.record_job(JOB_FORMATTER, MessageLevel::Info, JOB_OBSOLETE);
                }
                (Redraw::Skipped, FormatBeforeSave::of(failure))
            }
        };
        self.finish_format(pending.buffer, pending.save, pending.name, format)
            .or(formatted)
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
        if batch.root().is_some_and(|root| root != self.root.as_ref()) {
            return Redraw::Skipped;
        }
        self.tree.apply_watch(batch);
        self.reconcile_tree();
        self.start_watch_reload();
        // An open review shows the worktree, so a change of that worktree
        // captures it again. An agent that writes files therefore updates the
        // diff without a key. See `docs/diff-view.md`.
        self.refresh_review();
        self.report_watch_coverage(batch.coverage())
    }

    /// Reports that no watcher observes the workspace, once for each session.
    ///
    /// The editor stays fully usable: the refresh command reads the workspace
    /// again by hand. See `docs/files.md`.
    #[must_use]
    pub fn report_watch_unavailable(&mut self) -> Redraw {
        if self.watch_reported {
            return Redraw::Skipped;
        }
        self.watch_reported = true;
        self.set_message(WATCH_MISSING_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports a workspace that carries a watch in part, once for each session.
    ///
    /// A registration that covers the whole workspace reports nothing. Every
    /// other registration names its cause, because the watch limit of the host
    /// and the bound of the editor need two different actions. The editor stays
    /// fully usable in both cases, and the refresh command reads the workspace
    /// again by hand.
    ///
    /// The report shares the flag of the missing watcher, so one session shows
    /// one watch report and every later burst stays quiet. See
    /// `docs/files.md`.
    #[must_use]
    fn report_watch_coverage(&mut self, coverage: WatchCoverage) -> Redraw {
        if coverage.is_complete() || self.watch_reported {
            return Redraw::Skipped;
        }
        self.watch_reported = true;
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
                self.tree.apply_directory(&path, outcome);
                Redraw::Needed
            }
            WorkspaceResult::Mutated { outcome } => {
                self.end_tree_change();
                let redraw = self.publish_mutation(outcome);
                self.after_tree_change().or(redraw)
            }
        };
        self.reconcile_tree();
        if self.reload_due {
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
        if self.tree.reads_directory() {
            self.tree.abandon_request();
            self.set_message(failure.message(), MessageLevel::Error);
            return Redraw::Needed;
        }
        let slot = self.mutation_slot.take();
        self.release_slot(slot);
        self.tree.abandon_request();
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
        let slot = self.mutation_slot.take();
        // The pending operation names what the workspace performed, so the
        // fact reads it before the tree releases its request.
        let operation = self.tree.pending_mutation();
        let outcome = match outcome {
            DurableOutcome::Committed(outcome) => outcome,
            DurableOutcome::Unchanged(MutationError::Collision { entries }) => {
                self.release_slot(slot);
                return self.report_collision(entries);
            }
            DurableOutcome::Unchanged(error) => {
                self.release_slot(slot);
                self.tree.abandon_request();
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
            DurableOutcome::Indeterminate(report) => {
                match (slot, operation) {
                    (Some(slot), Some(operation)) => {
                        self.events.commit(
                            slot,
                            EditorEvent::WorkspaceReconciliationRequired { operation },
                        );
                    }
                    (slot, _) => self.release_slot(slot),
                }
                self.tree.abandon_request();
                self.tree.refresh_all();
                self.reload_due = true;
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
                self.events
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
        self.tree.release_hold();
        self.tree.apply_mutation(&outcome);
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
        let change = self.tree.pending_change();
        self.tree.abandon_request();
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
        if !self.presentation.file_sidebar_embedded() {
            return self.host_file_sidebar_viewport;
        }
        let area = self
            .tree_region
            .and_then(|id| self.windows.layout().area(id))?;
        let rows = NonZeroU16::new(area.height.saturating_sub(TREE_TITLE_ROWS))?;
        let cells = NonZeroU16::new(area.width)?;
        Some(Viewport::new(rows, cells))
    }

    /// Moves the visible tree rows so the selected row keeps the scroll margin.
    ///
    /// The sidebar reads the same margin as a buffer window, so both regions
    /// keep the same number of rows around the reader.
    fn reconcile_tree(&mut self) {
        let viewport = self.tree_viewport();
        self.tree
            .reconcile(viewport, usize::from(self.settings.display.scrolloff_rows));
    }

    /// Applies one completed file operation as one state transition.
    #[must_use]
    pub fn apply_file_result(&mut self, result: FileResult) -> Redraw {
        let mut redraw = self.publish_file_result(result);
        // The operations of the user run before every background operation.
        redraw = self.start_waiting().or(redraw);
        self.start_discards();
        if self.reload_due {
            self.start_watch_reload();
        }
        redraw.or(self.reconcile_recovery_question())
    }

    /// Publishes one completed file operation.
    fn publish_file_result(&mut self, result: FileResult) -> Redraw {
        let pending = self.file_pending.take();
        match result {
            FileResult::Opened { requested, outcome } => match (pending, outcome) {
                (
                    Some(PendingFile::SourceChangeOpen {
                        emphasis,
                        generation,
                    }),
                    Ok(file),
                ) => {
                    if !self.source_change_generation.is_current(generation) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::Obsolete));
                        return Redraw::Skipped;
                    }
                    if !emphasis.fits(file.text.line_count()) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::RangeOutsideBuffer));
                        return Redraw::Skipped;
                    }
                    let requested_path = self.root.as_path().join(emphasis.path().as_path());
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    if self.active_buffer().path() != Some(requested_path.as_path()) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    self.install_source_change_emphasis(emphasis);
                    self.source_change_result = Some(Ok(()));
                    redraw.or(Redraw::Needed)
                }
                (Some(PendingFile::SourceChangeOpen { .. }), Err(_)) => {
                    self.source_change_result = Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                    Redraw::Skipped
                }
                (Some(PendingFile::SourcePresentation(presentation)), Ok(file)) => {
                    if !presentation.fits(file.text.line_count()) {
                        self.source_presentation_result =
                            Some(Err(SourcePresentationRefusal::RangeOutsideBuffer));
                        return Redraw::Skipped;
                    }
                    let requested_path = self.root.as_path().join(presentation.path().as_path());
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    if self.active_buffer().path() != Some(requested_path.as_path()) {
                        self.source_presentation_result =
                            Some(Err(SourcePresentationRefusal::OpenFailed));
                        return redraw;
                    }
                    self.install_source_presentation(presentation);
                    self.source_presentation_result = Some(Ok(()));
                    redraw.or(Redraw::Needed)
                }
                (Some(PendingFile::SourcePresentation(_)), Err(_)) => {
                    self.source_presentation_result =
                        Some(Err(SourcePresentationRefusal::OpenFailed));
                    Redraw::Skipped
                }
                (Some(PendingFile::InitialOpen { scratch, revision }), Ok(file)) => {
                    let target = file.target.clone();
                    let window = self.windows.focused_window();
                    let redraw = self.publish_open(file, window, None);
                    let Some(loaded) = self.buffers.find_target(&target) else {
                        return redraw;
                    };
                    redraw.or(self.remove_initial_scratch(scratch, revision, loaded))
                }
                (
                    Some(PendingFile::Open {
                        window, position, ..
                    }),
                    Ok(file),
                ) => self.publish_open(file, window, position),
                (_, Ok(file)) => {
                    let window = self.windows.focused_window();
                    self.publish_open(file, window, None)
                }
                (pending, Err(error)) => {
                    let requested = match pending {
                        Some(PendingFile::Open {
                            typed: Some(typed), ..
                        }) => typed,
                        _ => requested.absolute(&self.root),
                    };
                    self.set_message(
                        format!("cannot open {}: {error}", requested.display()),
                        MessageLevel::Error,
                    );
                    Redraw::Needed
                }
            },
            FileResult::FormatFirst { buffer, target } => {
                self.format_before_path_save(buffer, target, pending)
            }
            FileResult::Saved {
                buffer,
                requested,
                target,
                outcome,
            } => {
                let (then, format, run, goal) = match pending {
                    Some(PendingFile::Save {
                        then,
                        format,
                        run,
                        goal,
                        ..
                    }) => (then, format, run, goal),
                    Some(
                        PendingFile::TreeChange { .. }
                        | PendingFile::Open { .. }
                        | PendingFile::InitialOpen { .. }
                        | PendingFile::SourceChangeOpen { .. }
                        | PendingFile::SourceChangeReload { .. }
                        | PendingFile::SourcePresentation(_)
                        | PendingFile::Reload { .. },
                    )
                    | None => (
                        AfterSave::Stay,
                        FormatBeforeSave::Silent,
                        None,
                        SaveGoal::Own(SaveIntent::Checked),
                    ),
                };
                self.publish_save(
                    buffer,
                    (&requested, target.as_ref()),
                    outcome,
                    then,
                    format,
                    run,
                    goal,
                )
            }
            FileResult::Reloaded { buffers } => {
                if let Some(PendingFile::SourceChangeReload {
                    target,
                    emphasis,
                    generation,
                }) = pending
                {
                    if !self.source_change_generation.is_current(generation) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::Obsolete));
                        return Redraw::Skipped;
                    }
                    let reload_succeeded = buffers.iter().any(|result| {
                        result.buffer == target.buffer
                            && matches!(
                                result.outcome,
                                Ok(ReloadOutcome::Unchanged | ReloadOutcome::Loaded(_))
                            )
                    });
                    let redraw = self.publish_reload(
                        buffers,
                        std::slice::from_ref(&target),
                        ReloadOrigin::SourceChange,
                    );
                    if !reload_succeeded {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    let requested = self.root.as_path().join(emphasis.path().as_path());
                    if self.active_buffer().path() != Some(requested.as_path()) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
                        return redraw;
                    }
                    if !emphasis.fits(self.active_buffer().text().line_count()) {
                        self.source_change_result =
                            Some(Err(SourceChangeEmphasisRefusal::RangeOutsideBuffer));
                        return redraw;
                    }
                    self.install_source_change_emphasis(emphasis);
                    self.source_change_result = Some(Ok(()));
                    return redraw.or(Redraw::Needed);
                }
                let Some(PendingFile::Reload {
                    targets, origin, ..
                }) = pending
                else {
                    // A newer request displaced this check, so its outcome
                    // describes buffer states that the editor already left.
                    return Redraw::Skipped;
                };
                let redraw = self.publish_reload(buffers, &targets, origin);
                if origin == ReloadOrigin::Discard {
                    self.finish_discards(&targets);
                }
                redraw
            }
        }
    }

    /// Reports that one file request produced no result.
    ///
    /// The buffer keeps every unsaved change, so the user can repeat the
    /// operation.
    #[must_use]
    pub fn abandon_file_request(&mut self, failure: FileRequestFailure) -> Redraw {
        let pending = self.file_pending.take();
        let slot = self.write_slot.take();
        self.release_slot(slot);
        self.file_outbox = None;
        let background = matches!(
            &pending,
            Some(PendingFile::Reload {
                origin: ReloadOrigin::Watch,
                ..
            })
        );
        match pending {
            Some(PendingFile::SourceChangeOpen { .. })
            | Some(PendingFile::SourceChangeReload { .. }) => {
                self.source_change_result = Some(Err(SourceChangeEmphasisRefusal::OpenFailed));
            }
            Some(PendingFile::Reload {
                ref targets,
                origin: ReloadOrigin::Discard,
                ..
            }) => self.finish_discards(targets),
            _ => {}
        }
        // A write of every modified buffer goes on past a write that could not
        // start, as past a write that failed. A cancellation ends the editor.
        let continued = match &pending {
            Some(PendingFile::Save {
                buffer,
                run: Some(run),
                ..
            }) if failure != FileRequestFailure::Cancelled => {
                let name = self
                    .buffers
                    .get(*buffer)
                    .map_or_else(String::new, |file| file.name().to_owned());
                let text = format!("cannot save {name}: {}", failure.message());
                Some(self.fail_save(text, Some(run.clone())))
            }
            _ => None,
        };
        // The operations of the user run before every background operation.
        let saved = self.start_waiting();
        self.start_discards();
        if self.reload_due {
            self.start_watch_reload();
        }
        if background {
            // The user asked for no background check, so its failure reports
            // nothing. The next burst asks again.
            return saved;
        }
        if let Some(redraw) = continued {
            return redraw;
        }
        self.set_message(failure.message(), MessageLevel::Error);
        Redraw::Needed
    }

    /// Takes the clipboard command that the bounded process service must run.
    ///
    /// The event loop never runs a clipboard command itself, so the command
    /// leaves the session as a request and returns as one output. See
    /// `docs/responsiveness.md`.
    pub fn take_clipboard_request(&mut self) -> Option<ProcessRequest> {
        self.clipboard_activity.dispatch()
    }

    /// Applies the output of one clipboard command.
    ///
    /// A refused submission and a failed command both reach this entry point as
    /// a typed failure. A failed write keeps the unnamed register, and a failed
    /// read falls back to it, so no clipboard failure loses editor data. See
    /// `docs/clipboard.md`.
    #[must_use]
    pub fn apply_clipboard_result(
        &mut self,
        output: Result<ProcessOutput, ClipboardFailure>,
    ) -> Redraw {
        let Some(work) = self.clipboard_activity.finish() else {
            // A newer operation displaced this one, so its output is obsolete.
            return Redraw::Skipped;
        };
        match work {
            ClipboardWork::Copy(value) => {
                let notice = self.clipboard.finish_copy(&value, output);
                self.report_clipboard(notice)
            }
            ClipboardWork::Paste(paste) => {
                let read = self.clipboard.finish_read(output);
                let pasted = self.publish_paste(paste, read);
                // The held input after the paste must find a new register value
                // already queued for the system clipboard.
                self.reconcile_clipboard().or(pasted)
            }
        }
    }

    /// Mirrors a new unnamed-register value into the system clipboard.
    ///
    /// A yank, a delete, and a change all write the unnamed register, so the
    /// register revision alone reports every value that the system clipboard
    /// must receive. See `docs/clipboard.md`.
    fn reconcile_clipboard(&mut self) -> Redraw {
        if self.registers.revision() == self.clipboard_revision {
            return Redraw::Skipped;
        }
        let redraw = match self.registers.unnamed().cloned() {
            Some(value) => self.start_clipboard(ClipboardWork::Copy(value)),
            None => Redraw::Skipped,
        };
        // A displaced paste can write the register again with the value that it
        // read from the system clipboard, and that value needs no write back.
        self.clipboard_revision = self.registers.revision();
        redraw
    }

    /// Starts one clipboard operation and resolves the one it displaces.
    fn start_clipboard(&mut self, work: ClipboardWork) -> Redraw {
        match work {
            ClipboardWork::Copy(value) => {
                let displaced = self.abandon_clipboard();
                let started = match self.clipboard.copy(&value) {
                    ClipboardStep::Done(notice) => self.report_clipboard(notice),
                    ClipboardStep::Waiting(request) => {
                        self.defer_clipboard(request, ClipboardWork::Copy(value))
                    }
                };
                started.or(displaced)
            }
            // The boundary reads nothing while the newest value of kvim is not
            // proven to be in the system clipboard. Such a paste finishes at
            // once from the register and displaces no write.
            ClipboardWork::Paste(paste) => match self.clipboard.read() {
                ClipboardStep::Done(read) => self.publish_paste(paste, read),
                ClipboardStep::Waiting(request) => {
                    let displaced = self.abandon_clipboard();
                    self.defer_clipboard(request, ClipboardWork::Paste(paste))
                        .or(displaced)
                }
            },
        }
    }

    /// Holds one operation until the bounded process service returns its output.
    fn defer_clipboard(&mut self, request: ProcessRequest, work: ClipboardWork) -> Redraw {
        self.clipboard_activity.queue(request, work);
        Redraw::Skipped
    }

    /// Resolves the pending clipboard operation from internal state alone.
    fn abandon_clipboard(&mut self) -> Redraw {
        match self.clipboard_activity.finish() {
            // The unnamed register still holds the value, so a dropped write
            // loses nothing.
            None | Some(ClipboardWork::Copy(_)) => Redraw::Skipped,
            Some(ClipboardWork::Paste(paste)) => {
                self.publish_paste(paste, ClipboardRead::Fallback(None))
            }
        }
    }

    /// Records where the paste of the current key lands.
    fn paste_target(&self) -> Option<PasteTarget> {
        // The file sidebar owns every key while it holds the focus.
        if self.sidebar_has_focus() {
            return None;
        }
        let window = self.windows.focused_window();
        Some(PasteTarget {
            origin: Origin {
                buffer: self.active,
                window,
                revision: self.active_buffer().text().revision(),
            },
            view: self.windows.state(window)?,
            editing: self.editing.clone(),
        })
    }

    /// Reports whether one resolved name selects a register beside the unnamed one.
    ///
    /// `None` and `"` both name the unnamed register, which the system
    /// clipboard mirrors. Every other name belongs to the editor alone, so a
    /// paste from it needs no clipboard read. See `docs/clipboard.md`.
    const fn names_another_register(register: Option<char>) -> bool {
        !matches!(register, None | Some('"'))
    }

    /// Applies one paste over the register value that the read resolved.
    ///
    /// A value from the system clipboard becomes the unnamed register first, so
    /// an external copy pastes exactly like a kvim yank.
    fn publish_paste(&mut self, paste: PendingPaste, read: ClipboardRead) -> Redraw {
        let PendingPaste {
            command,
            count,
            register,
            target,
        } = paste;
        let buffer = target
            .as_ref()
            .map_or(self.active, |target| target.origin.buffer);
        let notice = match read {
            ClipboardRead::Value(value) => {
                if self.buffers.get(buffer).is_some() {
                    self.registers.set_unnamed(register_value(value));
                    // The value came from the system clipboard, so it needs no
                    // write back.
                    self.clipboard_revision = self.registers.revision();
                }
                None
            }
            // A failed read falls back to the internal register, so a paste
            // always works.
            ClipboardRead::Fallback(notice) => notice,
        };
        let Some(target) = target else {
            return self.report_clipboard(notice);
        };
        let applied = self.paste_at(target, command, count, register);
        applied.or(self.report_clipboard(notice))
    }

    /// Applies one paste at the place of its key.
    ///
    /// A text change under the paste, such as a reload or a format, moves the
    /// recorded position. The paste then lands at the cursor that the window
    /// holds now, and it is dropped when the window left that buffer.
    fn paste_at(
        &mut self,
        target: PasteTarget,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    ) -> Redraw {
        let PasteTarget {
            origin,
            view,
            mut editing,
        } = target;
        let Some(file) = self.buffers.get(origin.buffer) else {
            return Redraw::Skipped;
        };
        let unchanged = file.text().revision() == origin.revision;
        let window =
            (self.windows.buffer(origin.window) == Some(origin.buffer)).then_some(origin.window);
        let mut state = match window.and_then(|window| self.windows.state(window)) {
            Some(current) if unchanged => view.resized(
                current.viewport().height_rows(),
                current.viewport().width_cells(),
            ),
            Some(current) => current,
            None if unchanged => view,
            None => return Redraw::Skipped,
        };
        let outcome = self.edit_buffer(
            origin.buffer,
            window,
            &mut editing,
            &mut state,
            |editing, context, window| {
                editing.apply_indented_with_register(
                    context,
                    window,
                    command,
                    count,
                    AutoIndent::PreviousLine,
                    register,
                )
            },
        );
        if window == Some(self.windows.focused_window()) {
            self.editing = editing;
            self.sync_context();
        }
        self.report(outcome)
    }

    /// Reports one clipboard notice on the message line.
    ///
    /// Every notice describes a clipboard that did not receive or return the
    /// value. The editor register still holds it, so the level stays a warning.
    fn report_clipboard(&mut self, notice: Option<ClipboardNotice>) -> Redraw {
        let Some(notice) = notice else {
            return Redraw::Skipped;
        };
        self.set_message(notice.to_string(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Queues one file request. The caller checked that no other one runs.
    fn start_file_request(&mut self, request: FileRequest, pending: PendingFile) -> Redraw {
        self.queue_file_request(request, pending);
        Redraw::Needed
    }

    /// Reports that a second operation cannot wait behind the running one.
    fn refuse_running_file_operation(&mut self) -> Redraw {
        self.set_message(FILE_OPERATION_RUNNING_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports whether a closing save must wait.
    ///
    /// It waits for the running file operation, and also for the format of an
    /// earlier save, because one format runs at a time.
    fn closing_save_blocked(&self) -> bool {
        self.file_pending.is_some() || self.save_behind_format().is_some()
    }

    /// Reports whether a write already waits.
    fn write_waits(&self) -> bool {
        !self.waiting.writes.is_empty()
    }

    /// Holds one write until the running file operation ends.
    ///
    /// A write of every modified buffer covers each waiting write of an own
    /// file, so it replaces those. A write to a named path stays. The callers
    /// refuse a second plain write of one buffer.
    fn wait_write(&mut self, write: WaitingWrite) -> Redraw {
        if matches!(write, WaitingWrite::All { .. }) {
            self.waiting.writes.retain(|waiting| {
                matches!(
                    waiting,
                    WaitingWrite::Buffer {
                        step: SaveStep::Write(_, SaveGoal::Path { .. }),
                        ..
                    }
                )
            });
        }
        self.waiting.writes.push_back(write);
        Redraw::Skipped
    }

    /// Holds one operation until nothing blocks it.
    ///
    /// Input waits while it waits, so only an open that no key asks for, such
    /// as a late definition answer, can find another one. It is refused.
    fn wait_blocking(&mut self, operation: BlockingFile) -> Redraw {
        // `Ctrl-C` keeps the write of a closing save, so the writes need room.
        let no_room = matches!(operation, BlockingFile::CloseSave { .. })
            && self.waiting.writes.len() >= WAITING_WRITES_MAX;
        if self.waiting.blocking.is_some() || no_room {
            return self.refuse_running_file_operation();
        }
        self.waiting.blocking = Some(operation);
        Redraw::Skipped
    }

    /// Starts the waiting operations once nothing blocks them.
    ///
    /// The write of every modified buffer queues its next save before this
    /// call, so it finishes completely first.
    fn start_waiting(&mut self) -> Redraw {
        let needs_format_slot = match self.waiting.writes.front() {
            Some(WaitingWrite::Buffer {
                step: SaveStep::Format(_),
                ..
            }) => true,
            Some(_) => false,
            None => matches!(
                self.waiting.blocking,
                Some(BlockingFile::CloseSave { .. } | BlockingFile::TreeChange { .. })
            ),
        };
        // A save that asks about a changed file is not finished.
        if self.asks_about_result()
            || self.file_pending.is_some()
            || (needs_format_slot && self.closing_save_blocked())
        {
            return Redraw::Skipped;
        }
        if let Some(write) = self.waiting.writes.pop_front() {
            let redraw = self.start_write(write);
            // A refused write runs nothing, so the next step follows now. Each
            // call takes one step out of the queue, which bounds the depth.
            return self.start_waiting().or(redraw);
        }
        match self.waiting.blocking.take() {
            Some(operation) => self.start_blocking(operation),
            None => Redraw::Skipped,
        }
    }

    /// Starts one write that waited.
    fn start_write(&mut self, write: WaitingWrite) -> Redraw {
        match write {
            WaitingWrite::Buffer { buffer, step, run } => match step {
                SaveStep::Write(format, goal) => {
                    self.start_buffer_save(buffer, AfterSave::Stay, format, run, goal)
                }
                SaveStep::Format(intent) => self.start_own_save(
                    buffer,
                    OwnSave {
                        then: AfterSave::Stay,
                        intent,
                    },
                ),
            },
            WaitingWrite::All { intent, end } => self.save_all_buffers(intent, end),
        }
    }

    /// Starts one operation that waited, over the target that exists now.
    fn start_blocking(&mut self, operation: BlockingFile) -> Redraw {
        match operation {
            BlockingFile::Open { path, target } => self.start_open(path, target),
            // A plain reload of a buffer that is still modified asks.
            BlockingFile::Reload { buffer, unsaved } => match self.buffers.get(buffer) {
                None => Redraw::Skipped,
                Some(_) => self.reload_named(buffer, unsaved),
            },
            BlockingFile::CloseWindow {
                region,
                buffer,
                unsaved,
            } => self.close_named_window(region, buffer, unsaved),
            BlockingFile::QuitAll { unsaved } => self.quit_all(unsaved),
            BlockingFile::RemoveBuffer { buffer, last } => self.remove_named_buffer(buffer, last),
            BlockingFile::TreeChange { change, overwrite } => {
                self.queue_tree_mutation(change, overwrite)
            }
            BlockingFile::CloseSave {
                buffer,
                window,
                step,
            } => {
                let then = AfterSave::CloseWindow(window);
                match step {
                    SaveStep::Format(intent) => {
                        self.start_own_save(buffer, OwnSave { then, intent })
                    }
                    SaveStep::Write(format, goal) => {
                        self.start_buffer_save(buffer, then, format, None, goal)
                    }
                }
            }
        }
    }

    /// Saves one buffer to its own file, after its format when it asks for one.
    fn start_own_save(&mut self, buffer: BufferId, save: OwnSave) -> Redraw {
        if self.formats_before_save(buffer) {
            self.request_format(buffer, save)
        } else {
            self.save_formatted(buffer, save, FormatBeforeSave::Silent)
        }
    }

    /// Writes the buffer after its format step, and starts what waited for it.
    fn finish_format(
        &mut self,
        buffer: BufferId,
        save: OwnSave,
        name: Option<NamedPath>,
        format: FormatBeforeSave,
    ) -> Redraw {
        let goal = match name {
            None => SaveGoal::Own(save.intent),
            Some(name) => SaveGoal::Path {
                path: name.path,
                typed: name.typed,
                intent: save.intent,
                formatted: true,
            },
        };
        // The editor accepted this save already, so a running file operation
        // never refuses it.
        if save.then == AfterSave::Stay
            && self.file_pending.is_some()
            && self.buffers.get(buffer).is_some()
        {
            return self.wait_write(WaitingWrite::Buffer {
                buffer,
                step: SaveStep::Write(format, goal),
                run: None,
            });
        }
        let saved = if self.buffers.get(buffer).is_some() {
            self.start_buffer_save(buffer, save.then, format, None, goal)
        } else {
            Redraw::Skipped
        };
        self.start_waiting().or(saved)
    }

    /// Puts one file request in the outbox for the event loop.
    fn queue_file_request(&mut self, request: FileRequest, pending: PendingFile) {
        debug_assert!(
            self.file_pending.is_none(),
            "the editor runs one file operation at a time"
        );
        debug_assert!(
            self.file_outbox.is_none(),
            "the event loop takes the queued request before the next command runs"
        );
        self.file_subject = match &request {
            FileRequest::Open(open) => file_name_of(open.path.as_path()),
            FileRequest::Reload(reload) => reload
                .targets
                .first()
                .map_or_else(String::new, |first| file_name_of(first.target.as_path())),
            FileRequest::Save(_) | FileRequest::SaveAs(_) => String::new(),
        };
        self.file_outbox = Some(request);
        self.file_pending = Some(pending);
    }

    /// Reads the file of the focused window again.
    ///
    /// `:e` reaches this entry point with [`UnsavedChanges::Protect`], and `:e!`
    /// with [`UnsavedChanges::Discard`]. A buffer that holds unsaved changes
    /// asks first, because the buffer text is then the only copy of that work.
    /// See `docs/files.md`.
    fn reload_active(&mut self, unsaved: UnsavedChanges) -> Redraw {
        self.reload_named(self.active, unsaved)
    }

    /// Reads the file of one buffer again, and asks before it loses work.
    fn reload_named(&mut self, buffer: BufferId, unsaved: UnsavedChanges) -> Redraw {
        // The reload and its question see the state after the save.
        if self.save_pending(Some(buffer)) {
            return self.wait_blocking(BlockingFile::Reload { buffer, unsaved });
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        if file.path().is_none() {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return Redraw::Needed;
        }
        if unsaved == UnsavedChanges::Discard {
            return self.reload_buffer(buffer, UnsavedText::Discard);
        }
        if !file.is_modified() {
            return self.reload_buffer(buffer, UnsavedText::Keep);
        }
        // The question names the buffer, so the user reads which file the
        // reload replaces before the answer.
        let question = format!("Reload {} and discard the unsaved changes", file.name());
        self.ask_confirmation(question, ConfirmedAction::DiscardOnReload { buffer })
    }

    /// Reads the file of one named buffer again.
    ///
    /// The caller names the buffer, so a confirmed reload reads the file of the
    /// buffer that its question named. An open that completes while the
    /// question waits makes another buffer active, and that buffer keeps its
    /// own text. See `docs/files.md`.
    fn reload_buffer(&mut self, buffer: BufferId, unsaved: UnsavedText) -> Redraw {
        let Some(file) = self.buffers.get(buffer) else {
            // Only an unload removes a buffer, and no key reaches the editor
            // while a question waits, so the buffer is always loaded here.
            debug_assert!(
                false,
                "the buffer list holds every buffer that a question named"
            );
            return Redraw::Skipped;
        };
        let Some(target) = file.target().cloned() else {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return Redraw::Needed;
        };
        let revision = file.text().revision();
        if self.file_pending.is_some() {
            let unsaved = match unsaved {
                UnsavedText::Keep => UnsavedChanges::Protect,
                UnsavedText::Discard => UnsavedChanges::Discard,
            };
            return self.wait_blocking(BlockingFile::Reload { buffer, unsaved });
        }
        self.start_file_request(
            FileRequest::Reload(ReloadRequest {
                targets: vec![ReloadTarget {
                    buffer,
                    target: target.clone(),
                    bytes_max: file.text().bytes_max(),
                    trigger: ReloadTrigger::Read,
                }],
                files: self.settings.files,
                state_directory: self.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: vec![PendingReload {
                    buffer,
                    target,
                    revision,
                    unsaved,
                }],
                origin: ReloadOrigin::Command,
            },
        )
    }

    /// Checks every loaded buffer against its file after a workspace change.
    ///
    /// The burst names no buffer: a content change carries no path, and a lost
    /// event leaves the named directories incomplete. The check therefore
    /// covers every loaded buffer, which the buffer list bounds. A buffer that
    /// holds unsaved changes is compared and never read, so no reload can
    /// replace work that no file holds.
    fn start_watch_reload(&mut self) {
        if self.file_pending.is_some() {
            // The editor runs one file operation at a time, so the check
            // follows the operation that already runs.
            self.reload_due = true;
            return;
        }
        self.reload_due = false;
        let ids = self.buffers.ids();
        debug_assert!(
            ids.len() <= RELOAD_TARGETS_MAX,
            "the buffer list bounds itself at BUFFERS_MAX entries"
        );
        let mut targets = Vec::new();
        let mut pending = Vec::new();
        for id in ids {
            let Some(file) = self.buffers.get(id) else {
                debug_assert!(false, "the list answers for every identity that it named");
                continue;
            };
            let Some(target) = file.target().cloned() else {
                // A buffer without a file name has no file to compare.
                continue;
            };
            let identity = file.identity();
            targets.push(ReloadTarget {
                buffer: id,
                target: target.clone(),
                bytes_max: file.text().bytes_max(),
                trigger: if file.is_modified() {
                    ReloadTrigger::Compare(identity)
                } else {
                    ReloadTrigger::Refresh(identity)
                },
            });
            pending.push(PendingReload {
                buffer: id,
                target,
                revision: file.text().revision(),
                unsaved: UnsavedText::Keep,
            });
        }
        if targets.is_empty() {
            return;
        }
        self.queue_file_request(
            FileRequest::Reload(ReloadRequest {
                targets,
                files: self.settings.files,
                state_directory: self.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: pending,
                origin: ReloadOrigin::Watch,
            },
        );
    }

    /// Returns the step that closes the window which asks for this save.
    fn close_after_save(&self) -> AfterSave {
        AfterSave::CloseWindow(self.windows.focused_region())
    }

    /// Saves the active buffer, and formats it first when the buffer asks.
    ///
    /// A formatter failure, a timeout, and an obsolete answer all still save
    /// the buffer, so the user never loses work to a language server. See
    /// `docs/language-services.md`.
    fn save_active(&mut self, then: AfterSave, intent: SaveIntent) -> Redraw {
        if let Some(redraw) = self.defer_save(then, SaveStep::Format(intent)) {
            return redraw;
        }
        let save = OwnSave { then, intent };
        if self.formats_before_save(self.active) {
            return self.request_format(self.active, save);
        }
        self.save_formatted(self.active, save, FormatBeforeSave::Silent)
    }

    /// Writes the active buffer to a path that the user named.
    ///
    /// The worker resolves the path. It asks for the format of `:w` when the
    /// path leads to the file of the buffer or names a buffer without a file.
    /// A copy leaves the buffer as it is, so it never formats.
    fn save_to(
        &mut self,
        typed: PathBuf,
        syntax: PathSyntax,
        intent: SaveIntent,
        then: AfterSave,
    ) -> Redraw {
        let expanded = match self.command_path(syntax, &typed, "save") {
            Ok(path) => path,
            Err(redraw) => return redraw,
        };
        // A trailing separator names a directory, which the contained form of
        // the path would drop.
        let requested = if expanded.as_os_str().as_encoded_bytes().ends_with(b"/") {
            Err(SaveError::Directory.to_string())
        } else {
            self.file_path(&expanded)
        };
        let path = match requested {
            Ok(path) => path,
            Err(reason) => {
                self.set_message(
                    format!("cannot save {}: {reason}", typed.display()),
                    MessageLevel::Error,
                );
                return Redraw::Needed;
            }
        };
        let goal = SaveGoal::Path {
            path,
            typed,
            intent,
            formatted: false,
        };
        let step = SaveStep::Write(FormatBeforeSave::Silent, goal.clone());
        if let Some(redraw) = self.defer_save(then, step) {
            return redraw;
        }
        self.start_buffer_save(self.active, then, FormatBeforeSave::Silent, None, goal)
    }

    /// Runs the format that a save to a path asked for.
    fn format_before_path_save(
        &mut self,
        buffer: BufferId,
        target: FileTarget,
        pending: Option<PendingFile>,
    ) -> Redraw {
        // The save wrote nothing, so it frees the slot of its file fact.
        let slot = self.write_slot.take();
        self.release_slot(slot);
        let Some(PendingFile::Save {
            then,
            goal:
                SaveGoal::Path {
                    path,
                    typed,
                    intent,
                    ..
                },
            ..
        }) = pending
        else {
            debug_assert!(false, "only a save to a path asks for its format");
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let save = OwnSave { then, intent };
        if file.path().is_some() {
            // The path leads to the file of the buffer, so this is `:w`.
            return if self.formats_before_save(buffer) {
                self.request_format(buffer, save)
            } else {
                self.save_formatted(buffer, save, FormatBeforeSave::Silent)
            };
        }
        // A formatting server holds no document of a buffer without a file, so
        // only an external formatter runs before the buffer has its name.
        let external = match formatter(self.languages, Some(target.as_path())) {
            Some(LanguageFormatter::External(declaration)) if !self.language.formats() => {
                Some(declaration)
            }
            Some(_) | None => None,
        };
        let Some(declaration) = external else {
            let goal = SaveGoal::Path {
                path,
                typed,
                intent,
                formatted: true,
            };
            return self.start_buffer_save(buffer, then, FormatBeforeSave::Silent, None, goal);
        };
        let request = FormatterRequest::new(
            declaration,
            target.as_path().to_path_buf(),
            file.text().revision(),
            file.text().to_string(),
        );
        let name = NamedPath { path, typed };
        self.language
            .start_format(buffer, save, Some(name), request);
        Redraw::Needed
    }

    /// Refuses a save that cannot start, or holds a closing save until it can.
    /// Returns `None` when the save starts now.
    fn defer_save(&mut self, then: AfterSave, step: SaveStep) -> Option<Redraw> {
        if self.access == EditorAccess::ViewOnly {
            return Some(self.refuse(Refusal::ViewOnly));
        }
        // A save can format first, so the capacity check runs here, before the
        // operation starts. The write itself reserves the slot that publishes
        // its fact. See `docs/embedding.md`.
        if !self.events.has_free_slot() {
            return Some(self.refuse(Refusal::Saturated));
        }
        match then {
            AfterSave::Stay if self.save_behind_format().is_some() => {
                self.set_message("one save is already running", MessageLevel::Warning);
                Some(Redraw::Needed)
            }
            AfterSave::Stay if self.write_waits() => Some(self.refuse_running_file_operation()),
            // No part of a save, its format included, runs beside a tree change.
            AfterSave::Stay
                if matches!(self.file_pending, Some(PendingFile::TreeChange { .. })) =>
            {
                Some(self.wait_write(WaitingWrite::Buffer {
                    buffer: self.active,
                    step,
                    run: None,
                }))
            }
            AfterSave::CloseWindow(window) if self.closing_save_blocked() => {
                Some(self.wait_blocking(BlockingFile::CloseSave {
                    buffer: self.active,
                    window,
                    step,
                }))
            }
            AfterSave::Stay | AfterSave::CloseWindow(_) => None,
        }
    }

    /// Returns the buffer and the step of the save that waits for its formatter
    /// answer, or `None` while no save waits for one.
    fn save_behind_format(&self) -> Option<(BufferId, OwnSave)> {
        let query = match self.language.pending {
            Some(PendingQuery {
                origin,
                purpose: QueryPurpose::FormatBeforeSave(save),
                ..
            }) => Some((origin.buffer, save)),
            Some(_) | None => None,
        };
        self.language.save_behind_format().or(query)
    }

    /// Reports whether a save that the user asked for is not finished, so it
    /// formats, waits, or writes. `None` asks about the save of any buffer.
    ///
    /// An operation that discards text, closes a buffer or a window, or quits
    /// waits for that save, because it must see the state after it (D-017).
    fn save_pending(&self, buffer: Option<BufferId>) -> bool {
        let affects = |saved: BufferId| buffer.is_none_or(|buffer| buffer == saved);
        let formats = self
            .save_behind_format()
            .is_some_and(|(saved, _)| affects(saved));
        let writes = match &self.file_pending {
            Some(PendingFile::Save { buffer, run, .. }) => {
                affects(*buffer)
                    || run
                        .as_ref()
                        .is_some_and(|run| run.remaining.iter().any(|&next| affects(next)))
            }
            _ => false,
        };
        let asks = match &self.confirmation {
            Some(OpenQuestion::Confirm(Confirmation {
                action: ConfirmedAction::OverwriteChanged { buffer, run, .. },
                ..
            })) => {
                affects(*buffer)
                    || run
                        .as_ref()
                        .is_some_and(|run| run.remaining.iter().any(|&next| affects(next)))
            }
            _ => false,
        };
        let waits = self.waiting.writes.iter().any(|write| match write {
            WaitingWrite::Buffer { buffer, .. } => affects(*buffer),
            WaitingWrite::All { .. } => true,
        }) || matches!(
            &self.waiting.blocking,
            Some(BlockingFile::CloseSave { buffer, .. }) if affects(*buffer)
        );
        formats || writes || waits || asks
    }

    /// Reports whether the active buffer formats before its next save.
    ///
    /// A buffer that no formatter serves, and a buffer whose question would
    /// replace another running question, saves without a format instead. The
    /// formatter test covers a buffer without a file name and a path that no
    /// adapter owns, so neither one starts a question that no formatter can
    /// answer. The per-buffer state stays unchanged in every case. See
    /// `docs/language-services.md`.
    fn formats_before_save(&self, buffer: BufferId) -> bool {
        if self.language.pending.is_some() || self.language.formats() {
            return false;
        }
        if self.buffer_formatter(buffer).is_none() {
            return false;
        }
        self.format_on_save(buffer) == FormatOnSave::Enabled
    }

    /// Formats one buffer before its save.
    ///
    /// An external formatter takes precedence over a formatting server, so the
    /// adapter of the path decides which path runs. See
    /// `docs/language-services.md`.
    fn request_format(&mut self, buffer: BufferId, save: OwnSave) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        // A waiting save can find its buffer closed, and then writes nothing.
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let Some(path) = file.path().map(Path::to_path_buf) else {
            debug_assert!(
                false,
                "the caller checked that the buffer holds a file name"
            );
            return self.save_formatted(buffer, save, FormatBeforeSave::Silent);
        };
        let revision = file.text().revision();
        if let Some(LanguageFormatter::External(declaration)) =
            formatter(self.languages, Some(&path))
        {
            // The run carries the exact text of this version, because the
            // answer replaces that text.
            let content = file.text().to_string();
            let request = FormatterRequest::new(declaration, path, file.text().revision(), content);
            self.language.start_format(buffer, save, None, request);
            return Redraw::Needed;
        }
        let origin = Origin {
            buffer,
            window: self.windows.focused_window(),
            revision,
        };
        self.language.pending = Some(PendingQuery::new(
            origin,
            QueryPurpose::FormatBeforeSave(save),
        ));
        self.queue_language(LanguageRequest::Query {
            buffer,
            path,
            revision,
            query: LanguageQuery::Format,
        });
        Redraw::Needed
    }

    /// Writes the buffer that one save asked for, after its format step.
    ///
    /// The buffer can leave the list while the formatter runs. It then held no
    /// unsaved change, so nothing is left to write.
    fn save_formatted(
        &mut self,
        buffer: BufferId,
        save: OwnSave,
        format: FormatBeforeSave,
    ) -> Redraw {
        let goal = SaveGoal::Own(save.intent);
        self.start_buffer_save(buffer, save.then, format, None, goal)
    }

    /// Writes one named buffer and runs the step that follows the save.
    ///
    /// The write of every modified buffer reaches a buffer that is not the
    /// active one, so the caller names the buffer that the request carries.
    fn start_buffer_save(
        &mut self,
        buffer: BufferId,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
        goal: SaveGoal,
    ) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            let redraw = self.refuse(Refusal::ViewOnly);
            return self.fail_start(buffer, Refusal::ViewOnly.note(), run, redraw);
        }
        let Some(file) = self.buffers.get(buffer) else {
            // A closed buffer held no unsaved text, so the run goes on. Each
            // step takes one buffer out of the run, which bounds the depth.
            return run.map_or(Redraw::Skipped, |run| {
                self.advance_save_all(run, SaveRun::Kept)
            });
        };
        let revision = file.text().revision();
        // Build the complete request before the operation starts, so a rejected
        // save never changes the buffer.
        let notice = WriteNotice::default();
        let Some(request) = self.save_request(buffer, &goal, &notice) else {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return self.fail_start(buffer, NO_FILE_NAME_NOTE, run, Redraw::Needed);
        };
        // The write owns the slot of its `FileWritten` fact before the write
        // starts, so a completed write can never lose that fact. A saturated
        // outbox refuses the save before the filesystem sees it. See
        // `docs/embedding.md`.
        if let Some(running) = &self.file_pending {
            // A save waits behind a write that `Ctrl-C` released.
            let writes = matches!(
                running,
                PendingFile::Save {
                    wait: SaveWait::Attached,
                    ..
                }
            );
            return match then {
                AfterSave::CloseWindow(window) => self.wait_blocking(BlockingFile::CloseSave {
                    buffer,
                    window,
                    step: SaveStep::Write(format, goal),
                }),
                AfterSave::Stay if writes || self.write_waits() => {
                    let redraw = self.refuse_running_file_operation();
                    self.fail_start(buffer, FILE_OPERATION_RUNNING_NOTE, run, redraw)
                }
                AfterSave::Stay => self.wait_write(WaitingWrite::Buffer {
                    buffer,
                    step: SaveStep::Write(format, goal),
                    run,
                }),
            };
        }
        debug_assert!(
            self.write_slot.is_none(),
            "the editor runs one file operation at a time"
        );
        let Ok(slot) = self.events.reserve() else {
            let redraw = self.refuse(Refusal::Saturated);
            return self.fail_start(buffer, Refusal::Saturated.note(), run, redraw);
        };
        let redraw = self.start_file_request(
            request,
            PendingFile::Save {
                buffer,
                then,
                format,
                run,
                goal,
                wait: SaveWait::Attached,
                notice,
                revision,
            },
        );
        self.write_slot = Some(slot);
        redraw
    }

    /// Counts a save that could not start as a failure of its run, so the run
    /// still reports and goes on. A single save keeps the report `redraw`.
    fn fail_start(
        &mut self,
        buffer: BufferId,
        reason: &str,
        run: Option<SaveAllRun>,
        redraw: Redraw,
    ) -> Redraw {
        let Some(run) = run else {
            return redraw;
        };
        let name = self
            .buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned());
        self.fail_save(format!("cannot save {name}: {reason}"), Some(run))
    }

    /// Returns the request that writes one buffer, or `None` for a save of the
    /// own file of a buffer that holds no file.
    fn save_request(
        &self,
        buffer: BufferId,
        goal: &SaveGoal,
        notice: &WriteNotice,
    ) -> Option<FileRequest> {
        let file = self.buffers.get(buffer)?;
        let content = render_content(file.text());
        let revision = file.text().revision();
        let snapshot = file.text().clone();
        let files = self.settings.files;
        let state_directory = self.state_directory.clone();
        let (expected, intent) = match goal {
            SaveGoal::Own(intent) => (file.identity(), *intent),
            SaveGoal::Approved(found) => (Some(*found), SaveIntent::Checked),
            SaveGoal::Path {
                path,
                intent,
                formatted,
                ..
            } => {
                let format_first = !formatted
                    && match file.path() {
                        Some(_) => self.formats_before_save(buffer),
                        None => {
                            self.language.pending.is_none()
                                && !self.language.formats()
                                && self.format_on_save(buffer) == FormatOnSave::Enabled
                        }
                    };
                let others = self
                    .buffers
                    .ids()
                    .into_iter()
                    .filter(|&other| other != buffer)
                    .filter_map(|other| self.buffers.get(other)?.target().cloned())
                    .collect();
                return Some(FileRequest::SaveAs(SaveAsRequest {
                    buffer,
                    root: Arc::clone(&self.root),
                    path: path.clone(),
                    own: file.target().map(|own| (own.clone(), file.identity())),
                    others,
                    content,
                    revision,
                    intent: *intent,
                    snapshot,
                    files,
                    state_directory,
                    format_first,
                    notice: notice.clone(),
                }));
            }
        };
        Some(FileRequest::Save(SaveRequest {
            buffer,
            target: file.target()?.clone(),
            content,
            revision,
            expected,
            intent,
            snapshot,
            files,
            state_directory,
            notice: notice.clone(),
        }))
    }

    /// Writes every modified buffer that holds a file name.
    ///
    /// The editor runs one file operation at a time, so the run collects its
    /// buffers first, starts the first save, and starts each later save from
    /// the completed one. A scratch buffer holds no file name, so no run ever
    /// queues it.
    ///
    /// No queued save formats first. A format asks the language server of the
    /// active buffer alone, and one question runs at a time, so a run of many
    /// buffers would answer for the wrong buffer. See
    /// `docs/language-services.md`.
    fn save_all_buffers(&mut self, intent: SaveIntent, end: RunEnd) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        if self.file_pending.is_some() {
            return self.wait_write(WaitingWrite::All { intent, end });
        }
        let (queued, unnamed): (Vec<BufferId>, Vec<BufferId>) = self
            .buffers
            .ids()
            .into_iter()
            .filter(|id| self.buffers.get(*id).is_some_and(FileBuffer::is_modified))
            .partition(|id| {
                self.buffers
                    .get(*id)
                    .is_some_and(|file| file.target().is_some())
            });
        let mut run = SaveAllRun {
            remaining: queued,
            written: 0,
            failures: None,
            unnamed: unnamed.len(),
            intent,
            end,
        };
        if run.remaining.is_empty() {
            if run.is_incomplete() || end == RunEnd::Quit {
                return self.finish_save_all(&run);
            }
            self.set_message("no modified buffer to save", MessageLevel::Info);
            return Redraw::Needed;
        }
        let first = run.remaining.remove(0);
        // The run travels with its save.
        self.start_buffer_save(
            first,
            AfterSave::Stay,
            FormatBeforeSave::Silent,
            Some(run),
            SaveGoal::Own(intent),
        )
    }

    /// Starts the next save of the running write of every modified buffer, or
    /// reports the complete run.
    fn advance_save_all(&mut self, mut run: SaveAllRun, save: SaveRun) -> Redraw {
        if save == SaveRun::Written {
            run.written = run.written.saturating_add(1);
        }
        if run.remaining.is_empty() {
            return self.finish_save_all(&run);
        }
        let next = run.remaining.remove(0);
        let goal = SaveGoal::Own(run.intent);
        self.start_buffer_save(
            next,
            AfterSave::Stay,
            FormatBeforeSave::Silent,
            Some(run),
            goal,
        )
    }

    /// Reports one complete run, and quits when the run ends with a quit.
    fn finish_save_all(&mut self, run: &SaveAllRun) -> Redraw {
        let level = if run.is_incomplete() {
            MessageLevel::Error
        } else {
            MessageLevel::Info
        };
        if let Some(report) = run.report() {
            self.set_save_report(report, level);
        }
        if run.end == RunEnd::Stay {
            return Redraw::Needed;
        }
        // A file that the user kept or that failed leaves its buffer modified,
        // so the quit refuses it as `:qa` does.
        let redraw = self.quit_all(UnsavedChanges::Protect).or(Redraw::Needed);
        // The reason of a failed write stays on the message line.
        if run.is_incomplete()
            && self.run != RunState::Finished
            && let Some(report) = run.report()
        {
            self.set_save_report(report, level);
        }
        redraw
    }

    /// Publishes one loaded buffer into the window that asked for it.
    ///
    /// The focus can move while the file loads. The window that asked then
    /// shows the file, and the focus stays. A window that is gone shows
    /// nothing, so the file loads as a hidden buffer.
    fn publish_open(
        &mut self,
        file: OpenedFile,
        window: WindowId,
        position: Option<PendingPosition>,
    ) -> Redraw {
        let OpenedFile {
            target,
            text,
            identity,
            recovery,
        } = file;
        // Two spellings of one path reach the same file, so the completed load
        // returns the buffer that already owns it.
        if let Some(existing) = self.buffers.find_target(&target) {
            self.discard_open_recovery(recovery, target.as_path().to_path_buf());
            return self
                .show_loaded(window, existing, position)
                .or(Redraw::Needed);
        }
        let name = target.as_path().display().to_string();
        let lines = text.line_count();
        let bytes = text.len_bytes();
        let path = target.as_path().to_path_buf();
        let loaded = FileBuffer::loaded(text, target, identity);
        let Some(id) = self.buffers.insert(loaded) else {
            self.discard_open_recovery(recovery, path);
            self.set_message(
                format!("the editor holds the maximum of {BUFFERS_MAX} buffers"),
                MessageLevel::Error,
            );
            return Redraw::Needed;
        };
        // The language services learn about the buffer through one open that
        // carries its exact text and version.
        self.language.mark_resync(id);
        let recovery_message = self.publish_recovery(id, recovery);
        if !recovery_message {
            self.set_message(format!("\"{name}\" {lines}L, {bytes}B"), MessageLevel::Info);
        }
        self.show_loaded(window, id, position).or(Redraw::Needed)
    }

    /// Shows one loaded buffer in the named window, and moves the cursor of the
    /// focused window to the jump target of that open.
    fn show_loaded(
        &mut self,
        window: WindowId,
        buffer: BufferId,
        position: Option<PendingPosition>,
    ) -> Redraw {
        if window == self.windows.focused_window() {
            let shown = self.switch_to(buffer);
            return position.map_or(shown, |position| self.move_to_target(position).or(shown));
        }
        if self.windows.buffer(window).is_none() || self.windows.buffer(window) == Some(buffer) {
            return Redraw::Skipped;
        }
        // The jump of an unfocused window is dropped, because its asker left.
        self.windows.set_buffer(window, buffer);
        self.restart_window_view(window);
        self.recent.touch(buffer);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Reports whether a waiting paste lands in this buffer.
    fn paste_targets(&self, buffer: BufferId) -> bool {
        match &self.clipboard_activity {
            ClipboardActivity::Queued {
                work: ClipboardWork::Paste(paste),
                ..
            }
            | ClipboardActivity::Running {
                work: ClipboardWork::Paste(paste),
            } => paste
                .target
                .as_ref()
                .is_some_and(|target| target.origin.buffer == buffer),
            ClipboardActivity::Idle
            | ClipboardActivity::Queued { .. }
            | ClipboardActivity::Running { .. } => false,
        }
    }

    /// Removes the unchanged construction scratch after the startup file loads.
    fn remove_initial_scratch(
        &mut self,
        scratch: BufferId,
        revision: BufferRevision,
        loaded: BufferId,
    ) -> Redraw {
        let unchanged = self.buffers.get(scratch).is_some_and(|buffer| {
            buffer.name() == SCRATCH_BUFFER_NAME
                && buffer.path().is_none()
                && !buffer.is_modified()
                && buffer.text().revision() == revision
        });
        // A paste that waits for the clipboard lands in the buffer of its key,
        // so that scratch stays, exactly as an edited one does.
        if !unchanged || self.paste_targets(scratch) || scratch == loaded || self.active != loaded {
            return Redraw::Skipped;
        }
        debug_assert_eq!(
            self.active, loaded,
            "publishing an opened file makes its loaded buffer active"
        );
        debug_assert!(
            self.buffers.len() >= 2,
            "the loaded startup file exists before its scratch is removed"
        );
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) == Some(scratch) {
                self.windows.set_buffer(window, loaded);
                self.restart_window_view(window);
            }
        }
        let removed = self.buffers.remove(scratch);
        debug_assert!(
            removed.is_some(),
            "the unchanged scratch was present when removal started"
        );
        self.recent.forget(scratch);
        self.language.forget(scratch);
        self.analysis.remove(&scratch);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Publishes one completed reload check.
    ///
    /// Each outcome passes the publication gate of its own buffer, so a buffer
    /// that moved or changed while the check ran keeps its text. See
    /// `docs/files.md`.
    fn publish_reload(
        &mut self,
        buffers: Vec<ReloadedBuffer>,
        targets: &[PendingReload],
        origin: ReloadOrigin,
    ) -> Redraw {
        let mut redraw = Redraw::Skipped;
        for result in buffers {
            let Some(target) = targets.iter().find(|target| target.buffer == result.buffer) else {
                debug_assert!(false, "the worker answers for the targets that it received");
                continue;
            };
            if !self.accepts_reload(target, &result) {
                continue;
            }
            redraw = redraw.or(match result.outcome {
                // The buffer already holds what the file holds.
                Ok(ReloadOutcome::Unchanged) => Redraw::Skipped,
                Ok(ReloadOutcome::Loaded(file)) => self.publish_reloaded_text(target, file, origin),
                Ok(ReloadOutcome::Conflict) => {
                    self.report_external(result.buffer, ExternalChange::Changed, origin)
                }
                // The file holds nothing, so a discard leaves the buffer empty.
                Ok(ReloadOutcome::Missing) if origin == ReloadOrigin::Discard => {
                    self.discard_to_empty(result.buffer)
                }
                Ok(ReloadOutcome::Missing) => {
                    self.report_external(result.buffer, ExternalChange::Missing, origin)
                }
                Err(error) => {
                    self.report_reload_error(result.buffer, result.target.as_path(), &error, origin)
                }
            });
        }
        redraw
    }

    /// Reports whether one reload outcome still describes its buffer.
    ///
    /// A buffer that moved or changed while the check ran no longer describes
    /// the target and text that the worker checked.
    fn accepts_reload(&self, target: &PendingReload, result: &ReloadedBuffer) -> bool {
        if result.target != target.target {
            return false;
        }
        self.buffers.get(target.buffer).is_some_and(|file| {
            file.target() == Some(&target.target) && file.text().revision() == target.revision
        })
    }

    /// Replaces one buffer with the text that its file holds now.
    fn publish_reloaded_text(
        &mut self,
        target: &PendingReload,
        file: OpenedFile,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(loaded) = self.buffers.get(target.buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        if target.unsaved == UnsavedText::Keep && loaded.is_modified() {
            // The safety rule of this path: only the user decides to lose work,
            // and only `:e!` and `:q!` carry that decision. A modified buffer
            // receives the comparing trigger, which reads no text at all, and a
            // buffer that changed while the check ran fails the version gate
            // above.
            debug_assert!(false, "a comparing target never carries reloaded text");
            return Redraw::Skipped;
        }
        debug_assert!(
            loaded.target() == Some(&file.target),
            "a reload reads the path that its own buffer holds"
        );
        self.replace_buffer_text(
            target.buffer,
            file.text,
            file.identity,
            target.unsaved,
            origin,
        )
    }

    /// Replaces the text of one loaded buffer with its saved state.
    ///
    /// Every window that shows the buffer keeps its own cursor and its own
    /// first visible row, and both clamp to the new text, so a file that became
    /// shorter leaves no cursor beyond its end.
    fn replace_buffer_text(
        &mut self,
        buffer: BufferId,
        text: TextBuffer,
        identity: Option<FileIdentity>,
        unsaved: UnsavedText,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(loaded) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        let lines = text.line_count();
        let bytes = text.len_bytes();
        loaded.reload(text, identity);
        let name = loaded.name().to_owned();
        if unsaved == UnsavedText::Discard {
            self.queue_recovery_checkpoint(buffer);
        }
        // The reloaded buffer counts its versions from the start, so every
        // value that a buffer version guards must restart with it.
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
        if origin != ReloadOrigin::SourceChange {
            self.source_change_emphasis = None;
            self.source_change_generation.invalidate();
        }
        let presentation_invalid = self
            .source_presentation
            .as_ref()
            .is_some_and(|presentation| {
                self.buffers
                    .get(buffer)
                    .and_then(FileBuffer::target)
                    .is_some_and(|target| target.relative_path() == Some(presentation.path()))
                    && !presentation.fits(lines)
            });
        if presentation_invalid {
            self.source_presentation = None;
        }
        self.text_changed(buffer, None);
        if origin == ReloadOrigin::Command {
            self.set_message(
                format!("\"{name}\" {lines}L, {bytes}B reloaded"),
                MessageLevel::Info,
            );
        }
        Redraw::Needed
    }

    /// Brings every position that refers to one buffer back into its text.
    ///
    /// Every change of a buffer text calls this in the same step, so no frame
    /// and no input reads a position of the previous text. `owner` names the
    /// window whose view made the change, so the editor already placed its
    /// cursor. Every other window follows the changed lines.
    fn text_changed(&mut self, buffer: BufferId, owner: Option<WindowId>) {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        let focused = self.windows.focused_window();
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) != Some(buffer) {
                continue;
            }
            // Only the focused window is in the active mode.
            let limit = if window == focused {
                self.editing.column_limit()
            } else {
                ColumnLimit::LastCharacter
            };
            let Some(state) = self.windows.state_mut(window) else {
                debug_assert!(false, "the identity list names leaves of the window tree");
                continue;
            };
            *state = if owner == Some(window) {
                state.with_anchor_inside(text)
            } else {
                state.following(text, text.line_splices(), limit, &self.settings.display)
            };
        }
        // A waiting operator belongs to the text that its key named.
        if buffer == self.active {
            self.resolver.abort_operator();
        }
        // The press named a character of the previous text, so the drag ends.
        if matches!(
            self.pointer_drag,
            PointerDragState::Dragging { buffer: dragged, .. } if dragged == buffer
        ) {
            self.pointer_drag = PointerDragState::Idle;
        }
        self.refresh_search();
        self.reconcile_viewports(None);
    }

    /// Records what another program did to the file of one buffer.
    ///
    /// The buffer keeps its text and stays editable, because that text is the
    /// only copy that kvim can still write. The answer names whether the editor
    /// must report the state: a background check reports one state once, so a
    /// workspace that changes often never fills the message line.
    fn mark_external(
        &mut self,
        buffer: BufferId,
        change: ExternalChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        let known = file.external_change() == Some(change);
        file.mark_external_change(change);
        if known && origin == ReloadOrigin::Watch {
            return Redraw::Skipped;
        }
        Redraw::Needed
    }

    /// Reports one external change that the editor cannot follow.
    fn report_external(
        &mut self,
        buffer: BufferId,
        change: ExternalChange,
        origin: ReloadOrigin,
    ) -> Redraw {
        if self.mark_external(buffer, change, origin) == Redraw::Skipped {
            return Redraw::Skipped;
        }
        let name = self
            .buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned());
        self.set_message(
            match change {
                ExternalChange::Changed => {
                    format!("{name} changed on disk; the buffer keeps its unsaved changes")
                }
                ExternalChange::Missing => {
                    format!("{name} is gone from disk; the buffer keeps the only copy")
                }
            },
            MessageLevel::Warning,
        );
        Redraw::Needed
    }

    /// Reports one file that changed but could not be read again.
    ///
    /// The buffer keeps its text, so a file that grew past the size limit, or
    /// that another program filled with bytes that are not text, still leaves
    /// the editor usable.
    fn report_reload_error(
        &mut self,
        buffer: BufferId,
        path: &Path,
        error: &OpenError,
        origin: ReloadOrigin,
    ) -> Redraw {
        if self.mark_external(buffer, ExternalChange::Changed, origin) == Redraw::Skipped {
            return Redraw::Skipped;
        }
        self.set_message(
            format!("cannot reload {}: {error}", path.display()),
            MessageLevel::Error,
        );
        Redraw::Needed
    }

    /// Publishes one completed save.
    ///
    /// The save writes the message line last, so its report also names a
    /// format that produced no document. A user therefore always reads whether
    /// the written file holds formatted content. See
    /// `docs/language-services.md`.
    fn publish_save(
        &mut self,
        buffer: BufferId,
        (requested, written): (&Path, Option<&FileTarget>),
        outcome: DurableOutcome<SavedBuffer, SaveError>,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
        goal: SaveGoal,
    ) -> Redraw {
        let slot = self.write_slot.take();
        let saved = match outcome {
            DurableOutcome::Committed(saved) => saved,
            DurableOutcome::Unchanged(error) => {
                self.release_slot(slot);
                if let SaveError::Conflict { found } = error {
                    return self.ask_overwrite_changed(buffer, found, then, format, run);
                }
                let shown = match &goal {
                    SaveGoal::Path { typed, .. } => typed.display(),
                    SaveGoal::Own(_) | SaveGoal::Approved(_) => requested.display(),
                };
                let text = match error {
                    SaveError::Exists => {
                        format!("cannot save {shown}: {error}; use :w! {shown} to overwrite it")
                    }
                    _ => format!("cannot save {shown}: {error}"),
                };
                return self.fail_save(text, run);
            }
            DurableOutcome::Indeterminate(report) => {
                match written {
                    Some(written) => self.publish_save_reconciliation(slot, written.location()),
                    None => self.release_slot(slot),
                }
                self.tree.refresh_all();
                self.reload_due = true;
                let text = match report.primary() {
                    // The file on disk is damaged, and the text names the way back.
                    SaveError::Partial { backup, .. } => format!(
                        "{} is only partly written; the old text is in {}",
                        requested.display(),
                        backup.display()
                    ),
                    _ => format!("cannot prove save of {}: {report}", requested.display()),
                };
                return self.fail_save(text, run);
            }
        };
        // The write reached the filesystem, so its mandatory fact publishes
        // through the slot that the save reserved. See `docs/embedding.md`.
        self.publish_write(slot, saved.target.location());
        let Some(target) = self.buffers.get_mut(buffer) else {
            // The buffer left the list while the save ran. The file holds its
            // text, so a running run counts the write and continues.
            return run.map_or(Redraw::Skipped, |run| {
                self.advance_save_all(run, SaveRun::Written)
            });
        };
        let lines = saved.lines;
        let name = saved.target.as_path().display().to_string();
        let bytes = saved.bytes;
        // A write to another path of a named buffer is a copy, which changes
        // nothing in the buffer.
        let copy = target.target().is_some_and(|own| *own != saved.target);
        let named = target.target().is_none();
        let applied = if copy {
            None
        } else {
            Some(target.apply_save(saved.target, saved.identity, saved.revision, &saved.content))
        };
        if named {
            // The new name selects the language, so the colors and the server
            // read the buffer again.
            self.analysis.remove(&buffer);
            self.language.mark_resync(buffer);
        }
        if !copy {
            self.notify_saved(buffer, saved.content);
        }
        // A current save deletes the record of the session. A stale one writes
        // the newer text.
        self.queue_recovery_checkpoint(buffer);
        // The saved file changed the working tree, so the recorded state of the
        // workspace changed with it.
        self.tree.request_git_status();
        let written = format!("\"{name}\" {lines}L, {bytes}B written");
        // The message line clips at the terminal width, and a path is the one
        // unbounded part of the report. The reason therefore leads, so a narrow
        // terminal clips the path and never the state of the written file.
        let report = match format.reason() {
            Some(reason) => format!("{reason}; {written}"),
            None => written,
        };
        self.set_save_report(report, format.level());
        // The run writes one buffer at a time, so the completed save starts the
        // next one. Every queued save stays, so no follow-up step runs here.
        if let Some(run) = run {
            return self.advance_save_all(run, SaveRun::Written);
        }
        // A stale apply means the buffer changed again while the save ran, so
        // the written file no longer holds the buffer text. The close does not
        // run then, because it could discard the text that the save missed.
        match (then, applied) {
            (AfterSave::Stay, _) | (AfterSave::CloseWindow(_), Some(SaveApplyOutcome::Stale)) => {
                Redraw::Needed
            }
            (AfterSave::CloseWindow(window), Some(SaveApplyOutcome::Current) | None) => {
                self.close_saved_window(window, buffer).or(Redraw::Needed)
            }
        }
    }

    /// Reports one failed write. A write of every modified buffer goes on with
    /// the next buffer.
    fn fail_save(&mut self, text: String, run: Option<SaveAllRun>) -> Redraw {
        self.set_message(text.as_str(), MessageLevel::Error);
        match run {
            Some(mut run) => {
                run.record_failure(&text);
                self.advance_save_all(run, SaveRun::Kept)
            }
            None => Redraw::Needed,
        }
    }

    /// Closes the window that asked for a completed save, under the `:q` rule.
    ///
    /// The focus can move while the save runs. Another focused region then
    /// keeps the focus. A window that is gone or shows another buffer stays.
    fn close_saved_window(&mut self, region: WindowId, buffer: BufferId) -> Redraw {
        let focused = self.windows.focused_region();
        let is_window = self.windows.buffer(region).is_some();
        if is_window && self.windows.buffer(region) != Some(buffer) {
            return Redraw::Skipped;
        }
        if focused == region {
            return self.close_window(UnsavedChanges::Protect);
        }
        // The sidebar asked and lost the focus, or the window is gone.
        if !is_window {
            return Redraw::Skipped;
        }
        if self.windows.window_count() == 1 {
            // The sidebar holds the focus beside the last window.
            if self.save_pending(None) {
                return self.wait_blocking(BlockingFile::CloseWindow {
                    region,
                    buffer,
                    unsaved: UnsavedChanges::Protect,
                });
            }
            match self.quit_blocker(None) {
                Some(blocker) => self.refuse_quit(blocker, QuitScope::Window),
                None => self.close_editor(),
            }
            return Redraw::Needed;
        }
        // A focused sidebar keeps the last editor window behind it, so both
        // return after the close.
        let editor_window = self.windows.focused_window();
        self.windows.focus_region(region);
        // A constrained layout can refuse the focus of a hidden window, and a
        // close would then remove another window.
        if self.windows.focused_region() == region {
            let outcome = self.windows.close_focused();
            debug_assert!(matches!(outcome, CloseOutcome::Closed(_)));
        }
        if editor_window != region {
            self.windows.focus_region(editor_window);
        }
        self.windows.focus_region(focused);
        self.follow_focused_window();
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Closes the focused window and ends the editor after the last window.
    ///
    /// Every close command passes through this method, so the active buffer
    /// follows the focus here. `:q` keeps every change, and it refuses to close
    /// the last window while a buffer blocks the quit (D-003). `:q!` discards
    /// the changes of the buffer that only the closed window shows (D-008). A
    /// close of the focused sidebar hides it and touches no buffer.
    fn close_window(&mut self, unsaved: UnsavedChanges) -> Redraw {
        let mode = self.editing.mode();
        let sidebar = self.windows.focused_region() != self.windows.focused_window();
        let window = self.windows.focused_window();
        let buffer = self.active;
        let discard = !sidebar && unsaved == UnsavedChanges::Discard;
        let quits = !sidebar && self.windows.window_count() == 1;
        // A quit waits for every save, and a window close for the save of its
        // buffer. A sidebar close touches no buffer.
        if !sidebar && self.save_pending((!quits).then_some(buffer)) {
            return self.wait_blocking(BlockingFile::CloseWindow {
                region: window,
                buffer,
                unsaved,
            });
        }
        if quits {
            let Some(blocker) = self.quit_blocker(discard.then_some(buffer)) else {
                self.close_editor();
                return Redraw::Needed;
            };
            if discard {
                self.discard_changes(buffer);
            }
            self.refuse_quit(blocker, QuitScope::Window);
        } else {
            let shown_elsewhere = self
                .windows
                .window_ids()
                .into_iter()
                .any(|other| other != window && self.windows.buffer(other) == Some(buffer));
            match self.windows.apply(Command::CloseWindow) {
                WindowOutcome::Changed => {}
                WindowOutcome::LastWindow => {
                    debug_assert!(false, "the tree holds another window or a sidebar");
                    return Redraw::Skipped;
                }
                WindowOutcome::Ignored | WindowOutcome::Unchanged => return Redraw::Skipped,
            }
            self.follow_focused_window();
            if discard && !shown_elsewhere {
                self.discard_changes(buffer);
            }
        }
        self.settle_after_close(mode);
        Redraw::Needed
    }

    /// Closes the window that a waiting close named.
    ///
    /// A window that is gone, or that shows another buffer, stays.
    fn close_named_window(
        &mut self,
        region: WindowId,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    ) -> Redraw {
        if self.windows.buffer(region) != Some(buffer) {
            return Redraw::Skipped;
        }
        let focused = self.windows.focused_region();
        self.windows.focus_region(region);
        // A constrained layout can refuse the focus of a hidden window.
        if self.windows.focused_region() != region {
            return Redraw::Skipped;
        }
        self.follow_focused_window();
        let redraw = self.close_window(unsaved);
        if focused != region {
            self.windows.focus_region(focused);
            self.follow_focused_window();
        }
        redraw
    }

    /// Ends the editor, as `:qa` and `:qa!` do.
    fn quit_all(&mut self, unsaved: UnsavedChanges) -> Redraw {
        if self.save_pending(None) {
            return self.wait_blocking(BlockingFile::QuitAll { unsaved });
        }
        let mode = self.editing.mode();
        let blocker = match unsaved {
            UnsavedChanges::Protect => self.quit_blocker(None),
            UnsavedChanges::Discard => None,
        };
        let Some(blocker) = blocker else {
            self.close_editor();
            return Redraw::Needed;
        };
        self.refuse_quit(blocker, QuitScope::All);
        self.settle_after_close(mode);
        Redraw::Needed
    }

    /// Returns the buffer whose unsaved changes block a quit.
    ///
    /// This is the only owner of that rule. The buffer of the focused window
    /// comes first, then the buffers of the other windows from the first leaf,
    /// and then the hidden buffers from the oldest. A buffer that the user
    /// discarded blocks no quit: `discarded` names the one that the running
    /// command discards, and the pending discards name the earlier ones.
    fn quit_blocker(&self, discarded: Option<BufferId>) -> Option<BufferId> {
        self.quit_blocker_except(discarded.as_slice())
    }

    /// [`Session::quit_blocker`] without the named buffers.
    fn quit_blocker_except(&self, excluded: &[BufferId]) -> Option<BufferId> {
        let focused = self.windows.buffer(self.windows.focused_window());
        let shown = self
            .windows
            .window_ids()
            .into_iter()
            .filter_map(|window| self.windows.buffer(window));
        focused
            .into_iter()
            .chain(shown)
            .chain(self.buffers.ids())
            .find(|id| {
                !excluded.contains(id)
                    && self.buffers.get(*id).is_some_and(|file| {
                        file.is_modified() && self.discards.get(id) != Some(&file.text().revision())
                    })
            })
    }

    /// Refuses a quit: shows the blocking buffer and names it.
    ///
    /// A window that shows the buffer takes the focus. Otherwise the focused
    /// window shows the buffer.
    fn refuse_quit(&mut self, blocker: BufferId, scope: QuitScope) {
        if self.windows.buffer(self.windows.focused_window()) != Some(blocker) {
            let shown = self
                .windows
                .window_ids()
                .into_iter()
                .find(|window| self.windows.buffer(*window) == Some(blocker));
            if let Some(window) = shown {
                self.windows.focus_region(window);
                self.follow_focused_window();
            }
        }
        // A constrained layout can refuse the focus of a hidden window.
        self.switch_to(blocker);
        let Some(file) = self.buffers.get(blocker) else {
            debug_assert!(false, "the quit rule names loaded buffers only");
            return;
        };
        let save = match file.target() {
            Some(_) => ":w",
            None => ":w <path>",
        };
        let discard = match scope {
            QuitScope::Window => "discard it with :q!",
            QuitScope::All => "discard every change with :qa!",
        };
        let message = format!(
            "{} holds unsaved changes; save it with {save} or {discard}",
            file.name()
        );
        self.set_message(message, MessageLevel::Error);
    }

    /// Restores the input state after a close moved the focus.
    ///
    /// A close keeps Insert mode, and it ends a selection.
    fn settle_after_close(&mut self, before: Mode) {
        let window = self.windows.focused_window();
        let Some(file) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        let mode = if before == Mode::Insert {
            Mode::Insert
        } else {
            Mode::Normal
        };
        self.editing.enter_mode(file.text(), state, mode);
        // The next window can show the same buffer with another cursor.
        self.settle_pointer_move();
        self.sync_context();
        self.reconcile_viewports(None);
    }

    /// Discards the unsaved changes of one buffer that no window shows.
    ///
    /// A buffer without a file name becomes empty at once. A file-backed buffer
    /// takes the content of its file through the reload path, which reads on a
    /// worker.
    fn discard_changes(&mut self, buffer: BufferId) {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        if !file.is_modified() {
            return;
        }
        if file.target().is_none() {
            self.discard_to_empty(buffer);
            return;
        }
        self.discards.insert(buffer, file.text().revision());
        self.start_discards();
    }

    /// Empties one buffer whose file holds no content.
    fn discard_to_empty(&mut self, buffer: BufferId) -> Redraw {
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return Redraw::Skipped;
        };
        let empty = TextBuffer::from_text("", file.text().bytes_max())
            .expect("an empty text fits every byte limit");
        self.replace_buffer_text(
            buffer,
            empty,
            None,
            UnsavedText::Discard,
            ReloadOrigin::Discard,
        )
    }

    /// Reads the files of the pending discards when no file operation runs.
    fn start_discards(&mut self) {
        if self.file_pending.is_some() {
            return;
        }
        let mut targets = Vec::new();
        let mut pending = Vec::new();
        for (&buffer, &revision) in &self.discards {
            let Some(file) = self.buffers.get(buffer) else {
                continue;
            };
            let Some(target) = file.target().cloned() else {
                continue;
            };
            targets.push(ReloadTarget {
                buffer,
                target: target.clone(),
                bytes_max: file.text().bytes_max(),
                trigger: ReloadTrigger::Read,
            });
            pending.push(PendingReload {
                buffer,
                target,
                revision,
                unsaved: UnsavedText::Discard,
            });
        }
        if targets.is_empty() {
            self.discards.clear();
            return;
        }
        self.queue_file_request(
            FileRequest::Reload(ReloadRequest {
                targets,
                files: self.settings.files,
                state_directory: self.state_directory.clone(),
            }),
            PendingFile::Reload {
                targets: pending,
                origin: ReloadOrigin::Discard,
            },
        );
    }

    /// Ends the discards that one read answered.
    ///
    /// A read that failed leaves its buffer modified, so the old text never
    /// shows as saved.
    fn finish_discards(&mut self, targets: &[PendingReload]) {
        for target in targets {
            if self.discards.get(&target.buffer) == Some(&target.revision) {
                self.discards.remove(&target.buffer);
            }
        }
    }

    /// Removes the active buffer from the buffer list, closes the other windows
    /// that show it, and opens the scratch buffer after the last one, as
    /// Neovim's `:bd` does.
    fn unload_active(&mut self) -> Redraw {
        self.remove_active_buffer(LastBuffer::OpenScratch, OtherWindows::Close)
    }

    /// Removes the active buffer from the buffer list and ends the editor after
    /// the last one, as Neovim's `:q` does.
    fn close_active(&mut self) -> Redraw {
        self.remove_active_buffer(LastBuffer::CloseEditor, OtherWindows::Follow)
    }

    /// Removes the buffer that a waiting removal named. A buffer that is gone
    /// removes nothing.
    fn remove_named_buffer(&mut self, buffer: BufferId, last: LastBuffer) -> Redraw {
        if self.buffers.get(buffer).is_none() {
            return Redraw::Skipped;
        }
        let shown = self.active;
        let _ = self.switch_to(buffer);
        let redraw = match last {
            LastBuffer::OpenScratch => self.unload_active(),
            LastBuffer::CloseEditor => self.close_active(),
        };
        if shown != buffer && self.buffers.get(shown).is_some() {
            let _ = self.switch_to(shown);
        }
        redraw
    }

    /// Removes the active buffer from the buffer list.
    ///
    /// `last` names what happens when the removed buffer was the only loaded
    /// one, which is the single difference between closing and unloading.
    ///
    /// A buffer that still holds unsaved text stays, because removing it would
    /// destroy that text without an answer. The one exception is the last
    /// buffer of [`LastBuffer::CloseEditor`]: that removal ends the editor, so
    /// the quit rule of [`Session::close_window`] owns the unsaved text and
    /// refuses before anything is lost.
    ///
    /// `others` names what happens to the unfocused windows that show the
    /// removed buffer. The focused window always shows the replacement.
    fn remove_active_buffer(&mut self, last: LastBuffer, others: OtherWindows) -> Redraw {
        let id = self.active;
        // Stage the replacement before the removal, so no window ever points at
        // a buffer that the list no longer holds.
        // The previously used buffer follows, as Neovim's `:bd` shows the
        // alternate buffer. The lowest identity is the fallback for a buffer
        // that the order does not hold.
        let other = self
            .recent
            .most_recent_other(id)
            .or_else(|| self.buffers.ids().into_iter().find(|other| *other != id));
        let quits = other.is_none() && last == LastBuffer::CloseEditor;
        if self.save_pending((!quits).then_some(id)) {
            return self.wait_blocking(BlockingFile::RemoveBuffer { buffer: id, last });
        }
        if quits {
            return self.close_window(UnsavedChanges::Protect);
        }
        if self.active_buffer().is_modified() {
            let note = match self.active_buffer().target() {
                Some(_) => UNSAVED_UNLOAD_NOTE,
                None => UNSAVED_UNNAMED_UNLOAD_NOTE,
            };
            self.set_message(note, MessageLevel::Error);
            return Redraw::Needed;
        }
        let next = match other {
            Some(next) => next,
            None => {
                let scratch = FileBuffer::scratch(&self.settings.files);
                let Some(next) = self.buffers.insert(scratch) else {
                    debug_assert!(false, "one loaded buffer leaves room for a scratch buffer");
                    return Redraw::Skipped;
                };
                next
            }
        };
        let closed = self
            .document_path(self.active)
            .map(|path| LanguageRequest::Close { path });
        self.forget_buffer(id);
        if let Some(request) = closed {
            self.queue_language(request);
        }
        let focused = self.windows.focused_window();
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) != Some(id) {
                continue;
            }
            if others == OtherWindows::Close && window != focused {
                // The focused window stays in the tree, so no close ends it.
                // A window that the layout hides closes too.
                let outcome = self.windows.close(window);
                debug_assert!(matches!(outcome, CloseOutcome::Closed(_)));
                continue;
            }
            self.windows.set_buffer(window, next);
            // The window shows other text now, so its view restarts.
            self.restart_window_view(window);
        }
        let redraw = self.switch_to(next);
        self.set_message(last.note(), MessageLevel::Info);
        redraw.or(Redraw::Needed)
    }

    /// Removes one buffer from the list and from every state that names it.
    fn forget_buffer(&mut self, id: BufferId) {
        self.close_recovery(id);
        self.buffers.remove(id);
        self.recent.forget(id);
        self.discards.remove(&id);
        self.language.forget(id);
        self.analysis.remove(&id);
    }

    /// Shows one loaded buffer in the focused window.
    ///
    /// A window that starts to show other text restarts its cursor and its
    /// selection anchor, because both describe the previous buffer. Every other
    /// window keeps its own view.
    fn switch_to(&mut self, id: BufferId) -> Redraw {
        let window = self.windows.focused_window();
        let previous = self.windows.buffer(window);
        self.windows.set_buffer(window, id);
        let shows_new_text = previous != Some(id);
        if shows_new_text {
            self.restart_window_view(window);
        }
        if self.active == id {
            return if shows_new_text {
                Redraw::Needed
            } else {
                Redraw::Skipped
            };
        }
        debug_assert!(
            self.buffers.get(id).is_some(),
            "a caller switches only to a loaded buffer"
        );
        self.follow_focused_window();
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Checks that the use order names only loaded buffers.
    fn debug_assert_recent_loaded(&self) {
        debug_assert!(
            self.recent.ids().all(|id| self.buffers.get(id).is_some()),
            "the session forgets a buffer in the use order when it leaves the list"
        );
    }

    /// Restarts the view of one window at the top of the buffer that it shows.
    fn restart_window_view(&mut self, window: WindowId) {
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the caller names a leaf of the window tree");
            return;
        };
        *state = state.showing_new_buffer();
    }

    /// Runs one accepted search query.
    fn run_search(&mut self, text: &str) -> Redraw {
        let query = match SearchQuery::new(text, SearchDirection::Forward) {
            Ok(query) => query,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        // The query is valid, so the search moves the cursor to its first
        // match. Vim treats that move as a jump, so the position under the
        // search prompt joins the list before the move. A query that finds no
        // match records the line that the cursor already holds, which the list
        // folds into the entry that names it.
        self.record_jump();
        let Some(active) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Redraw::Skipped;
        };
        let matches = query.matches(active.text(), &self.settings.search);
        let revision = active.text().revision();
        let window = self.windows.focused_window();
        let Some(mut state) = self.windows.state(window) else {
            debug_assert!(false, "the layout always keeps the focused window visible");
            return Redraw::Needed;
        };
        let context = CommandContext {
            buffer: active.text(),
            settings: &self.settings,
            search: Some(&query),
        };
        let outcome = self.editing.search(&context, &mut state, &query);
        if let Some(slot) = self.windows.state_mut(window) {
            *slot = state;
        }
        self.search = Some(ActiveSearch {
            query,
            matches,
            buffer: self.active,
            revision,
        });
        if outcome == CommandOutcome::SearchMissed {
            self.set_message("no match", MessageLevel::Warning);
        }
        Redraw::Needed
    }

    /// Ends the active buffer search.
    ///
    /// The highlighted matches disappear, and the cursor stays where the last
    /// move left it. `Esc` and `Ctrl-C` both reach this entry point.
    fn end_search(&mut self) -> Redraw {
        if self.search.take().is_none() {
            return Redraw::Skipped;
        }
        Redraw::Needed
    }

    /// Moves the file-tree selection to the next or the previous match.
    fn select_tree_match(&mut self, direction: SearchDirection) -> Redraw {
        if self.tree.select_match(direction) == TreeMatchOutcome::Missed {
            self.set_message("no match", MessageLevel::Warning);
        }
        Redraw::Needed
    }

    /// Closes the open prompt and restores the editor mode.
    ///
    /// A picker owns its own prompt, so the closed prompt also closes the
    /// picker. The editor state below the overlay never changed, so the
    /// previous view returns exactly as it was.
    fn close_prompt(&mut self) {
        self.prompt = None;
        self.picker = None;
        // The completion belongs to the command line, so its walk and its files
        // leave the session with it and fill no list of a later line.
        self.completion_walk = CompletionWalk::Unasked;
        self.sync_context();
    }

    /// Moves input to the owner that holds the keys.
    ///
    /// Three owners can be open at the same time, and they own the keys in one
    /// order. An open confirmation owns them first because its dialog draws
    /// over the prompt and resolves input directly. One `Enter` therefore
    /// reaches the confirmation alone. An open prompt owns them next. The scope
    /// of the focus owns them last. Each owner therefore returns the keys to
    /// the next owner that is still open, so a question that opened over a
    /// prompt returns them to that prompt and not to the scope below it.
    ///
    /// The function derives the owner from the open state alone, so no caller
    /// records what to return to. Every entry point that opens or closes an
    /// owner calls it.
    fn sync_context(&mut self) {
        let below = self.input_scope().context();
        let context = if self.confirmation.is_some() {
            below.open_confirmation()
        } else if let Some(prompt) = self.prompt.as_ref() {
            below.open_prompt(prompt.kind)
        } else {
            below
        };
        self.resolver.set_context(context);
    }

    /// Reports one command outcome on the message line.
    fn report(&mut self, outcome: CommandOutcome) -> Redraw {
        match outcome {
            CommandOutcome::RegisterEmpty => {
                self.set_message("the register is empty", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::HistoryExhausted => {
                self.set_message("no further change", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::SearchMissed => {
                self.set_message("no match", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::Rejected => {
                self.set_message("the input passes an editor limit", MessageLevel::Error);
                Redraw::Needed
            }
            CommandOutcome::Changed | CommandOutcome::Applied => Redraw::Needed,
            // An aborted operator and an unhandled command leave the visible
            // state as it was.
            CommandOutcome::OperatorAborted | CommandOutcome::Unhandled => Redraw::Skipped,
        }
    }

    /// Replaces the message line.
    /// Sets the report of a finished save.
    fn set_save_report(&mut self, text: impl Into<String>, level: MessageLevel) {
        self.set_message(text, level);
        if let Some(message) = &mut self.message {
            message.save_report = true;
        }
    }

    fn set_message(&mut self, text: impl Into<String>, level: MessageLevel) {
        // The message line and the statusline own every editor report. The
        // notification overlay carries language server progress alone, so an
        // ordinary report never reaches a second surface. See
        // `docs/language-services.md`.
        let message = Message::new(text, level);
        // Every message reaches the message line through this one call, so the
        // log holds every message, including one that another message replaces.
        // See `docs/windows.md`.
        self.log
            .record(self.clock, LogSource::MessageLine, level, message.text());
        self.message = Some(message);
    }

    /// Empties the message line and reports whether it held a message.
    fn clear_message(&mut self) -> Redraw {
        if self.message.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Recomputes the search matches after the buffer changed.
    ///
    /// The scan is bounded by the search limits of the `editor` module, so it
    /// stays inside the event-loop budget.
    fn refresh_search(&mut self) {
        let Some(active) = self.buffers.get(self.active) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let revision = active.text().revision();
        let Some(search) = self.search.as_mut() else {
            return;
        };
        if search.buffer == self.active && search.revision == revision {
            return;
        }
        search.matches = search.query.matches(active.text(), &self.settings.search);
        search.buffer = self.active;
        search.revision = revision;
    }

    /// Resizes every visible viewport to its text area and follows its cursor.
    ///
    /// The window tree sizes a viewport to the complete window rectangle,
    /// because it holds no buffer and no settings. The session knows the winbar
    /// row and the gutter width, so it publishes the real text area here. The
    /// scroll margin then applies to the cells that the reader actually sees.
    ///
    /// Every window reconciles against its own buffer and its own cursor, so a
    /// move in one window scrolls that window alone. See `docs/windows.md`.
    fn reconcile_viewports(&mut self, scrolled: Option<WindowId>) {
        let display = self.settings.display;
        let regions: Vec<(WindowId, Rect)> = self
            .windows
            .layout()
            .regions()
            .iter()
            .filter(|region| region.kind == RegionKind::Surface)
            .map(|region| (region.id, region.area))
            .collect();
        for (id, area) in regions {
            if Some(id) == scrolled {
                continue;
            }
            let Some(buffer) = self.windows.buffer(id) else {
                continue;
            };
            let Some(file) = self.buffers.get(buffer) else {
                debug_assert!(false, "every window points at one loaded buffer");
                continue;
            };
            let text = file.text();
            let (area, _) = self.source_area(id, area);
            let geometry = text_surface_geometry(area, text, &display);
            let width = NonZeroU16::new(geometry.text_width()).unwrap_or(NonZeroU16::MIN);
            let height = NonZeroU16::new(geometry.content.height).unwrap_or(NonZeroU16::MIN);
            let Some(slot) = self.windows.state_mut(id) else {
                continue;
            };
            *slot = slot.resized(height, width).reconciled(text, &display);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PointerDragState {
    Idle,
    Dragging {
        window: WindowId,
        buffer: BufferId,
        anchor: CharPosition,
    },
}

/// The border that a pointer drag moves.
///
/// A press can land on the one cell where a vertical and a horizontal border
/// cross. The state then holds both candidates, and the first movement selects
/// the one whose orientation matches the dominant axis of that movement. The
/// state holds at most one border for each orientation, so it stays bounded.
/// See `docs/windows.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BorderDragState {
    /// No press holds a border.
    Idle,
    /// A press holds the borders under one cell, and no movement chose one.
    Pending {
        vertical: Option<BorderId>,
        horizontal: Option<BorderId>,
        at: CellPosition,
    },
    /// One border follows the pointer.
    Capturing { border: BorderId, at: CellPosition },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SidebarClick {
    path: PathBuf,
    at: Duration,
    position: CellPosition,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum SidebarClickState {
    #[default]
    Idle,
    AwaitingRelease(SidebarClick),
    AwaitingSecondPress(SidebarClick),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PointerScrollTarget {
    Window(WindowId),
    Tree,
    Completion,
    Picker,
}

/// The lookup of a session whose host passed none, which names no variable.
fn no_variable(_name: &str) -> Option<OsString> {
    None
}

/// The message that a refused unload shows.
const UNSAVED_UNLOAD_NOTE: &str = "the buffer holds unsaved changes; save it before the unload";

/// The message that a refused unload of a buffer without a file shows.
const UNSAVED_UNNAMED_UNLOAD_NOTE: &str =
    "the buffer holds unsaved changes; save it with :w <path> before the unload";

/// The message that a save without a file name shows.
const NO_FILE_NAME_NOTE: &str = "the buffer holds no file name; use :w <path> to name one";

/// The message that the format-on-save toggle of a buffer without a formatter
/// shows.
const NO_FORMATTER_NOTE: &str = "no formatter serves this buffer";

/// The refusal of an operation that cannot wait behind the running one.
const FILE_OPERATION_RUNNING_NOTE: &str = "one file operation is already running";

/// The reason that the save report of a failed formatter run names.
const FORMATTER_FAILED_NOTE: &str = "the formatter failed, so the file holds unformatted content";

/// Returns the last name of one path, as a notice shows a file.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The reason that the save report of a stopped format names.
const FORMATTER_STOPPED_NOTE: &str =
    "the format was stopped, so the file holds unformatted content";

/// The reason that the save report of a formatter that is absent names.
const FORMATTER_MISSING_NOTE: &str =
    "the formatter is not installed, so the file holds unformatted content";

/// The message that a comment toggle without a line-comment token shows.
const NO_COMMENT_TOKEN_NOTE: &str =
    "no language adapter provides a line-comment token for this buffer";

/// The message that a diagnostic jump without any diagnostic shows.
const NO_DIAGNOSTIC_NOTE: &str = "the buffer holds no diagnostic";

/// The message that the diagnostic float shows while the cursor marks none.
const NO_DIAGNOSTIC_AT_CURSOR_NOTE: &str = "no diagnostic at the cursor";

/// The message that a reveal of a buffer without a file name shows.
const NO_REVEAL_PATH_NOTE: &str =
    "the buffer holds no file name; the file tree shows the workspace";

/// The message that a server position outside the buffer shows.
const OUTSIDE_BUFFER_NOTE: &str = "the language server named a position outside the buffer";

/// The message that a backward step at the oldest recorded position shows.
const OLDEST_JUMP_NOTE: &str = "the jump list holds no older position";

/// The message that a forward step at the newest recorded position shows.
const NEWEST_JUMP_NOTE: &str = "the jump list holds no newer position";

/// The message that a step into a buffer without a file shows.
///
/// The editor dropped the buffer and no file holds its text, so nothing can
/// bring the recorded position back.
const UNLOADED_JUMP_NOTE: &str = "the jump target buffer is gone";

/// Returns the number of rows that one region of the review shows.
///
/// The fixed presentation decides which chrome rows remain embedded, so the
/// review uses the same body height as its painter and the window tree.
fn review_body_rows(area: Rect, presentation: EditorPresentation) -> u16 {
    shell_areas(area, presentation).body.height
}

/// Reports whether the sidebar owns one command.
///
/// The sidebar table binds these commands, so a key that reaches one of them
/// while the sidebar holds the focus acts on the tree. Every other command
/// falls through to the owner that the session picks next, which is how a
/// leader sequence reaches its command from the sidebar. See
/// `docs/input-actions.md`.
const fn tree_owns(command: Command) -> bool {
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

/// The message that a refused diff capture writes once.
const DIFF_UNAVAILABLE_NOTE: &str =
    "the changes are unavailable: git refused the read of this worktree";

const GIT_MISSING_NOTE: &str =
    "the `git` command is not available; the file tree shows no repository state";

/// The message that a refused workspace watch shows once for each session.
const WATCH_MISSING_NOTE: &str =
    "the workspace watcher could not start; the file tree updates on a refresh";

/// The action that a workspace without a complete watch always offers.
const WATCH_REFRESH_ACTION: &str = "the file tree updates on a refresh";

/// Returns the report of a workspace that carries a watch in part.
///
/// The note names the cause first, because the message line shows the start of
/// a long report. The host refuses a watch at a limit that `setting` names, and
/// the user raises that limit. A bound of the editor needs no setting, because
/// the refresh command reads the workspace by hand.
///
/// A platform that publishes no name of its watch limit still reports the
/// refusal and its cause. See `docs/files.md`.
pub(super) fn watch_coverage_note(coverage: WatchCoverage, setting: Option<&str>) -> String {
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
        causes.push("the workspace passes the watch bounds of the editor".to_owned());
    }
    let action = match (coverage.at_limit, setting) {
        (true, Some(setting)) => format!("raise `{setting}`"),
        (true, None) => "raise the watch limit of the host".to_owned(),
        (false, _) => WATCH_REFRESH_ACTION.to_owned(),
    };
    format!("{}; {action}", causes.join(" and "))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TreeMutationQueueRefusal {
    ViewOnly,
    Saturated,
    Tree(TreeRefusal),
}

fn file_sidebar_hold_refusal(refusal: TreeRefusal) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeRefusal::NoSelection => FileSidebarClipboardRefusal::NoSelection,
        TreeRefusal::EntryGone => FileSidebarClipboardRefusal::EntryGone,
        TreeRefusal::EmptyName
        | TreeRefusal::NameHasPath
        | TreeRefusal::EmptyComponent
        | TreeRefusal::NameTooLong
        | TreeRefusal::PathTooDeep
        | TreeRefusal::ClipboardEmpty
        | TreeRefusal::OutsideWorkspace
        | TreeRefusal::Busy => unreachable!("holding a selected entry cannot produce {refusal:?}"),
    }
}

fn file_sidebar_paste_refusal(refusal: TreeRefusal) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeRefusal::ClipboardEmpty => FileSidebarClipboardRefusal::ClipboardEmpty,
        TreeRefusal::EntryGone => FileSidebarClipboardRefusal::EntryGone,
        TreeRefusal::OutsideWorkspace => FileSidebarClipboardRefusal::OutsideWorkspace,
        TreeRefusal::NoSelection
        | TreeRefusal::EmptyName
        | TreeRefusal::NameHasPath
        | TreeRefusal::EmptyComponent
        | TreeRefusal::NameTooLong
        | TreeRefusal::PathTooDeep
        | TreeRefusal::Busy => unreachable!("staging a paste cannot produce {refusal:?}"),
    }
}

fn file_sidebar_queue_refusal(refusal: TreeMutationQueueRefusal) -> FileSidebarClipboardRefusal {
    match refusal {
        TreeMutationQueueRefusal::ViewOnly => FileSidebarClipboardRefusal::ViewOnly,
        TreeMutationQueueRefusal::Saturated => FileSidebarClipboardRefusal::Saturated,
        TreeMutationQueueRefusal::Tree(TreeRefusal::Busy) => FileSidebarClipboardRefusal::Busy,
        TreeMutationQueueRefusal::Tree(refusal) => {
            unreachable!("queuing a staged paste cannot produce {refusal:?}")
        }
    }
}

/// The title band of the hover float.
const HOVER_TITLE: &str = " Hover ";

/// The title band of the diagnostic float.
const DIAGNOSTIC_TITLE: &str = " Diagnostics ";

mod files;
pub use files::FileReach;
mod held_input;
mod language_state;
mod question;
mod recovery;
mod recovery_question;
mod tree_change;
mod waiting;

pub(crate) use held_input::HELD_INPUTS_MAX;
#[cfg(test)]
pub(crate) use held_input::{HELD_FILE_FULL_NOTE, HELD_INPUT_FULL_NOTE};
use held_input::{HeldInput, InputHold};
use question::{Answers, QuestionFace, QuestionInput};
use recovery::Recovery;
pub use recovery::{
    RecoveryCheckpointResult, RecoveryDecision, RecoveryDecisionError, RecoveryIdentity,
    RecoveryOutcome, RecoveryRefused, RecoveryStatus,
};
pub(crate) use recovery::{RecoveryLane, RecoverySubmissionFailure};
pub(crate) use recovery_question::RecoveryQuestion;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
