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

use std::ffi::OsString;
use std::num::NonZeroU16;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;

use kvim_core::TextBuffer;
use kvim_editor::{EditingState, Registers};
use kvim_input::{
    BindingScope, Command, CommandAuthority, InputContextSnapshot, Mode, PasteText,
    PendingOperator, PromptEdit, PromptKind, Registry, Resolution, Resolver, StepBack,
};
use kvim_language::document_position;
use kvim_path::WorktreeRoot;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, PointerAction, PointerButton, TerminalEvent};
use kvim_ui::{RegionKind, WindowId};
use kvim_workspace::{BufferId, Buffers, FileBuffer, PickerKind, RecoveryLookup, SaveIntent};

use super::buffer_view::text_surface_geometry;
use super::chrome::shell_areas;
use super::clipboard::ClipboardAccess;
use super::embed::{
    CursorRequest, CursorShape, EditorAccess, EditorInstanceId, EditorPresentation, GeometryError,
    InputRequest, Reduction, ReductionOutcome, Refusal, fits,
};
use super::float::FloatStep;
use super::jumps::JumpDirection;
use super::language::{AfterSave, DiagnosticJump, LanguageRequest, LanguageState};
use super::overlay::WhichKeyView;
use super::recent_buffers::RecentBuffers;
use super::theme::Theme;
use super::tree::{TreeChange, TreeRefusal};
use super::window::{WindowOutcome, Windows};

use waiting::SaveWait;
pub(crate) use waiting::StoppedWork;
pub use waiting::{UnconfirmedWrite, WAIT_NOTICE_DELAY};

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
    /// The wait for a language server: its notice, the older findings, the float.
    language_wait: LanguageWait,
    /// The jobs that `Ctrl-C` gave up and the driver has not cancelled yet.
    stopped_work: Vec<StoppedWork>,
    /// The message line, the log, the notifications, the outbox and outcome of
    /// the running reduction, and the clock.
    out: Sinks,
    /// What the host gave this editor: identity, access, area, settings, root.
    env: Env,
    buffers: Buffers,
    /// The file operation that runs, the ones that wait, and their bookkeeping.
    files: FileOps,
    /// The buffer that the session last followed to the focused window.
    follow: FocusFollow,
    /// The loaded buffers in use order, which picks the buffer that follows an
    /// unload (D-001). Its size follows the buffer list itself, a structural
    /// bound and not a tunable limit.
    recent: RecentBuffers,
    windows: Windows,
    /// The file-tree sidebar, its region, and its once-only reports.
    sidebar: SidebarState,
    /// The open picker and the once-only report of a missing `rg`.
    picker: PickerSlot,
    editing: EditingState,
    registers: Registers,
    /// The system clipboard boundary, its policy, and its running operation.
    clipboard: ClipboardState,
    /// The input that waits behind a paste (D-017).
    hold: InputHold,
    /// The command that a worker runs over text that is not resident.
    far: FarCommands,
    /// The files, the loads, and the pages of the large buffers.
    large: LargeFiles,
    /// The buffers above the threshold of the services that read the whole
    /// text.
    whole_text: WholeText,
    /// The text reads of a host.
    host_texts: HostTexts,
    resolver: Resolver,
    /// The language adapters, the highlighter, and the analysis of every buffer.
    analysis: AnalysisState,
    /// The recovery lanes and the injected state directory.
    recovery: RecoveryState,
    /// The language-server requests, diagnostics, and per-buffer settings.
    ///
    /// The session never speaks the protocol. It builds bounded requests, and
    /// the event loop hands them to the language services. See
    /// `docs/language-services.md`.
    language: LanguageState,
    /// The host source presentation and change emphasis.
    source: SourceView,
    /// The commit marks of each buffer and the jobs that keep them.
    commit: CommitMarks,
    /// The incoming changes of each buffer that the user did not see yet.
    incoming: IncomingChanges,
    /// The files with incoming changes, newest first, for `Space gc` and `]c`.
    change_list: ChangeList,
    /// The window that follows the newest incoming change, for `Space gf`.
    follow_window: FollowWindow,
    /// The accepted search query.
    search: SearchState,
    /// The prompt line and the workspace walk that completes its path.
    prompt: PromptState,
    /// The confirmation that waits for a named choice, while one is open.
    ///
    /// At most one question waits, so a second request opens none. See
    /// `docs/input-actions.md`.
    confirmation: Confirmations,
    /// The host-owned command line session and the host probe of `:diagnostics`.
    host: HostCommandLine,
    /// The pointer gestures that span several events.
    pointer: PointerState,
    run: RunState,
}

mod analysis;
mod build;
mod clipboard_ops;
mod close;
mod command_line;
mod commit_marks;
mod completion_walk;
pub use completion_walk::{CompletionDone, CompletionWork};
mod confirm;
mod dispatch;
mod editing;
mod effect;
mod env;
mod event_loop;
mod file_ops;
mod focus_follow;
mod follow;
mod glue;
mod held_input;
mod host_api;
mod host_command;
mod host_text;
mod jumps;
mod keys;
mod language_ops;
mod language_state;
mod language_wait;
mod large_file;
mod large_restore;
mod line_colors;
mod messages;
mod out;
mod pickers;
mod pointer;
mod prompt;
mod question;
mod recovery;
mod recovery_decision;
mod recovery_question;
mod reduction;
mod residency;
mod which_key;
use self::env::Env;
use self::out::Sinks;
use self::source_view::SourceView;
mod search;
mod sidebar;
mod source_reports;
mod source_view;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod test_unit;
mod tree_change;
mod types;
mod waiting;
mod whole_text;

use crate::change_list::ChangeList;
use crate::changes::IncomingChanges;
use analysis::AnalysisState;
pub use analysis::{AnalysisRequest, AnalysisResult};
use clipboard_ops::{ClipboardState, ClipboardWork, PendingPaste};
use close::UnsavedChanges;
use command_line::no_variable;
use commit_marks::CommitMarks;
pub(crate) use commit_marks::{CommitDifferenceResult, CommitTextResult};
use completion_walk::CompletionWalk;
pub(crate) use confirm::ConfirmedAction;
use confirm::{Confirmations, OpenQuestion, YesNo, dialog_key};
pub use file_ops::open::FileReach;
use file_ops::save::RunEnd;
use file_ops::{FileOps, PendingFile, WaitingWrite};
use focus_follow::FocusFollow;
pub use follow::FollowState;
use follow::FollowWindow;
pub(crate) use held_input::HELD_INPUTS_MAX;
use held_input::{HeldInput, InputHold};
use host_command::HostCommandLine;
use host_text::HostTexts;
pub use host_text::{
    HostLoad, HostServices, HostStorage, HostTextId, HostTextOutcome, HostTextRange,
    HostTextRefusal, HostTextResult, HostTextState,
};
use language_wait::{LanguageWait, PositionQuestion};
use large_file::LargeFiles;
pub(crate) use large_file::{LargeJob, LargeResult, LargeSlot};
pub use messages::{Message, MessageLevel};
use pickers::PickerSlot;
use pointer::{PointerScrollTarget, PointerState, SidebarClickState};
pub(crate) use prompt::PromptLine;
use prompt::PromptState;
use question::QuestionInput;
use recovery::RecoveryState;
pub use recovery::{
    RecoveryCheckpointResult, RecoveryDecision, RecoveryDecisionError, RecoveryIdentity,
    RecoveryOutcome, RecoveryRefused, RecoveryStatus,
};
pub(crate) use recovery::{RecoveryLane, RecoverySubmissionFailure};
pub(crate) use residency::FarCommandResult;
use residency::{EditRequest, FarCommands};
use search::SearchState;
use sidebar::SidebarState;
#[cfg(test)]
pub(crate) use sidebar::watch_coverage_note;
pub use types::{
    EditorDiagnosticSummary, EditorFormatterStatus, EditorStatus, FileRequestFailure,
    HostProbeFailure, Redraw, RunState,
};
use types::{EditorStatusContext, cursor_shape, editor_status, focus_direction};
pub(crate) use types::{
    JOB_ANALYSIS, JOB_OBSOLETE, JOB_REFUSED, JOB_WALK, Visible, diagnostic_summary,
};
use whole_text::WholeText;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
