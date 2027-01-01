//! The shared values of the session: the redraw answer, the run state, the job
//! names of the editor log, the failures of a request, and the status that a
//! frame reads.

use std::collections::BTreeMap;
use std::path::Path;

use ratatui::layout::Rect;

use kvim_editor::{Cursor, EditingState, WindowState};
use kvim_input::{Command, Mode};
use kvim_language::{
    Diagnostic, DiagnosticSeverity, HighlightSpan, LanguageFormatter, LanguageRegistry,
};
use kvim_path::WorktreeRelativePath;
use kvim_settings::EditorSettings;
use kvim_ui::{Direction, WindowId};
use kvim_workspace::{BufferId, Buffers, FileTarget};

use super::analysis::BufferAnalysis;
use super::confirm::OpenQuestion;
use super::language_wait::OlderFindings;
use super::large_file::LargeFiles;
use super::search::ActiveSearch;
use super::{Message, PromptLine};
use crate::embed::{CursorShape, EditorAccess, EditorInstanceId, EditorPresentation};
use crate::findings::FindingIndex;
use crate::float::Float;
use crate::language::{FormatOnSave, LanguageState, formatter};
use crate::notify::NotificationBoard;
use crate::overlay::WhichKeyView;
use crate::picker::PickerState;
use crate::source_presentation::SourcePresentation;
use crate::theme::Theme;
use crate::tree::TreeSidebar;
use crate::window::Windows;

use super::commit_marks::CommitMarks;
use crate::changes::IncomingChanges;

/// The name of the buffer analysis in the editor log.
///
/// A job name holds no buffer name and no path, so every repeat of one outcome
/// carries the same text and collapses into one entry. See
/// `docs/responsiveness.md`.
pub(crate) const JOB_ANALYSIS: &str = "analysis";

/// The name of the path-completion walk in the editor log.
pub(crate) const JOB_WALK: &str = "walk";

/// The name of the external formatter in the editor log.
pub(super) const JOB_FORMATTER: &str = "formatter";

/// The outcome of one result that a newer buffer version displaced.
///
/// Every job that a buffer version gates names this same outcome, so a reader
/// searches one text for every obsolete result.
pub(crate) const JOB_OBSOLETE: &str = "rejected: the buffer changed";

/// The outcome of one analysis that the bounded worker service refused.
pub(crate) const JOB_REFUSED: &str = "refused: the worker service accepted no job";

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
    pub(super) const fn message(self) -> &'static str {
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
    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::Saturated => "the editor is busy; run the host report again",
            Self::Cancelled => "the host report was cancelled",
            Self::Timeout => "the host report passed its deadline",
        }
    }
}

/// Returns the cursor shape that one editor mode asks for.
///
/// Insert mode asks for a vertical bar, and every other mode asks for a block.
/// The host decides whether to apply the request. See `docs/windows.md`.
pub(super) const fn cursor_shape(mode: Mode) -> CursorShape {
    match mode {
        Mode::Insert => CursorShape::Bar,
        Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock => CursorShape::Block,
    }
}

/// Returns the direction that one focus command names.
///
/// Only a focus command can reach the outer edge of this editor, so the window
/// commands that resize, split, and close name no direction here.
pub(super) const fn focus_direction(command: Command) -> Option<Direction> {
    match command {
        Command::FocusWindowLeft => Some(Direction::Left),
        Command::FocusWindowDown => Some(Direction::Down),
        Command::FocusWindowUp => Some(Direction::Up),
        Command::FocusWindowRight => Some(Direction::Right),
        _ => None,
    }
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
    /// Whether the statusline names findings that describe an older text.
    pub older_findings: bool,
    pub formatter: EditorFormatterStatus,
}

impl EditorStatus<'_> {
    pub(crate) const fn format_on_save(self) -> Option<FormatOnSave> {
        match self.formatter {
            EditorFormatterStatus::Unavailable => None,
            EditorFormatterStatus::AvailableDisabled => Some(FormatOnSave::Disabled),
            EditorFormatterStatus::AvailableEnabled => Some(FormatOnSave::Enabled),
        }
    }
}

pub(crate) fn diagnostic_summary<'a>(
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
) -> EditorDiagnosticSummary {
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
pub(crate) struct Visible<'a> {
    pub(super) instance: EditorInstanceId,
    pub(super) access: EditorAccess,
    pub(crate) area: Rect,
    pub(crate) presentation: EditorPresentation,
    pub(crate) theme: Theme,
    pub(crate) settings: &'a EditorSettings,
    pub(crate) windows: &'a Windows,
    /// The file-tree sidebar, which paints its own region.
    pub(crate) tree: &'a TreeSidebar,
    /// The open picker, which covers every other region.
    pub(crate) picker: Option<&'a PickerState>,
    /// Every loaded buffer, because each window shows its own buffer.
    pub(crate) buffers: &'a Buffers,
    /// The buffer that the editing state and the active search belong to.
    pub(crate) active: BufferId,
    pub(super) analysis: &'a BTreeMap<BufferId, BufferAnalysis>,
    /// The language adapters of this build, which decide whether a buffer
    /// reports a format-on-save state.
    pub(super) languages: LanguageRegistry,
    /// The published diagnostics and the language-service state.
    pub(super) language: &'a LanguageState,
    /// The findings of an older text that the active buffer shows.
    pub(super) older_findings: Option<OlderFindings>,
    pub(crate) source_presentation: Option<&'a SourcePresentation>,
    /// The commit marks of every buffer.
    pub(crate) commit_marks: &'a CommitMarks,
    /// The incoming changes of every buffer.
    pub(crate) incoming: &'a IncomingChanges,
    /// The follow window and its winbar label, while a window follows.
    pub(crate) follow: Option<(WindowId, String)>,
    /// The load state of each large buffer, for the winbar.
    pub(crate) large: &'a LargeFiles,
    pub(crate) editing: &'a EditingState,
    pub(crate) search: Option<&'a ActiveSearch>,
    pub(crate) prompt: Option<&'a PromptLine>,
    /// The open confirmation, which owns input above all underlying state.
    pub(crate) confirmation: Option<&'a OpenQuestion>,
    pub(crate) message: Option<&'a Message>,
    pub(crate) float: Option<&'a Float>,
    /// The open which-key overlay, with the hints and the keys that reached
    /// them.
    pub(crate) which_key: Option<WhichKeyView<'a>>,
    /// The notification board that the bottom-right overlay paints.
    pub(crate) notifications: &'a NotificationBoard,
}

impl Visible<'_> {
    /// Returns the highlight spans of one buffer.
    ///
    /// An empty list renders plain text, which every unsupported, cancelled, or
    /// rejected analysis must also do.
    pub(crate) fn highlights(&self, buffer: BufferId) -> &[HighlightSpan] {
        self.analysis
            .get(&buffer)
            .map_or(&[][..], BufferAnalysis::highlights)
    }

    /// Returns the diagnostics of one buffer, in ascending position order.
    #[cfg(test)]
    pub(crate) fn diagnostics(&self, buffer: BufferId) -> Vec<&Diagnostic> {
        self.language.diagnostics(buffer)
    }

    /// Returns the indexed findings of one buffer.
    ///
    /// No finding renders no decoration and no sign, which every buffer without
    /// a language server also does.
    pub(crate) fn findings(&self, buffer: BufferId) -> &FindingIndex {
        self.language.findings(buffer)
    }

    /// Returns the semantic facts that status publication and rendering share.
    pub(crate) fn status(&self) -> EditorStatus<'_> {
        editor_status(EditorStatusContext {
            active: self.active,
            buffers: self.buffers,
            windows: self.windows,
            mode: self.editing.mode(),
            settings: self.settings,
            languages: self.languages,
            language: self.language,
            older_findings: self.older_findings,
            instance: self.instance,
            access: self.access,
        })
    }
}

pub(super) struct EditorStatusContext<'a> {
    pub(super) active: BufferId,
    pub(super) buffers: &'a Buffers,
    pub(super) windows: &'a Windows,
    pub(super) mode: Mode,
    pub(super) settings: &'a EditorSettings,
    pub(super) languages: LanguageRegistry,
    pub(super) language: &'a LanguageState,
    pub(super) older_findings: Option<OlderFindings>,
    pub(super) instance: EditorInstanceId,
    pub(super) access: EditorAccess,
}

pub(super) fn editor_status(context: EditorStatusContext<'_>) -> EditorStatus<'_> {
    let EditorStatusContext {
        active,
        buffers,
        windows,
        mode,
        settings,
        languages,
        language,
        older_findings,
        instance,
        access,
    } = context;
    let Some(buffer) = buffers.get(active) else {
        unreachable!("the session always keeps the active buffer loaded");
    };
    let cursor = windows
        .state(windows.focused_window())
        .map_or(Cursor::ORIGIN, WindowState::cursor);
    let diagnostics = language.findings(active).summary();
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
        // The report can arrive before the next transition.
        older_findings: older_findings.is_some_and(|older| {
            older.names(active) && language.report_owed(active, buffer.text().revision())
        }),
        formatter,
    }
}

/// Returns the last name of one path, as a notice shows a file.
pub(super) fn file_name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
