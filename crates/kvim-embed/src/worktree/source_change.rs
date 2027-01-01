//! The call that names one outside change, and the follow state.
//!
//! A host such as Maschine names the file that its agent wrote. The editor
//! checks that file at once and labels the incoming change. The label shows
//! in `Space gp` and in the change list. See `docs/changes.md`.

use std::sync::Arc;

use kvim_path::WorktreeRelativePath;
use kvim_tui::__private::{
    FollowState as TuiFollowState, SourceChangeRange as TuiSourceChangeRange,
    SourceReport as TuiSourceReport, SourceReportOutcome as TuiSourceReportOutcome,
    SourceReportRefusal as TuiSourceReportRefusal, SourceReportResult as TuiSourceReportResult,
};
use thiserror::Error;

use super::{SourceLineRange, WorktreeEditor};

/// The longest source label in bytes.
///
/// The value is `NAME_MAX` of the operating system, the longest file name. A
/// label is a name of that kind (D-022).
pub const SOURCE_LABEL_BYTES_MAX: usize = 255;

/// The bounded label of the source of a change, for example an agent name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeSource(Arc<str>);

impl ChangeSource {
    /// Creates a label of at most [`SOURCE_LABEL_BYTES_MAX`] bytes.
    ///
    /// ```
    /// use kvim_embed::{ChangeSource, ChangeSourceError};
    ///
    /// assert_eq!(ChangeSource::new("agent")?.as_str(), "agent");
    /// assert_eq!(ChangeSource::new(""), Err(ChangeSourceError::Empty));
    /// # Ok::<(), ChangeSourceError>(())
    /// ```
    pub fn new(label: impl Into<String>) -> Result<Self, ChangeSourceError> {
        let label = label.into();
        if label.is_empty() {
            return Err(ChangeSourceError::Empty);
        }
        if label.len() > SOURCE_LABEL_BYTES_MAX {
            return Err(ChangeSourceError::TooLong { bytes: label.len() });
        }
        Ok(Self(Arc::from(label)))
    }

    /// Returns the label.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a source label was refused.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum ChangeSourceError {
    /// The label holds no byte.
    #[error("a source label holds at least one byte")]
    Empty,
    /// The label holds more than [`SOURCE_LABEL_BYTES_MAX`] bytes.
    #[error("a source label holds {bytes} bytes, more than {SOURCE_LABEL_BYTES_MAX}")]
    TooLong {
        /// The bytes of the refused label.
        bytes: usize,
    },
}

/// One change that a host names: a contained path, the label of its source,
/// and optionally the changed lines.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceChange {
    path: WorktreeRelativePath,
    source: ChangeSource,
    ranges: Vec<SourceLineRange>,
}

impl SourceChange {
    /// Creates a change whose lines the editor computes.
    #[must_use]
    pub const fn new(path: WorktreeRelativePath, source: ChangeSource) -> Self {
        Self {
            path,
            source,
            ranges: Vec::new(),
        }
    }

    /// Names the changed lines.
    ///
    /// The ranges replace the computed hunks when they fit the text after
    /// the check. Otherwise the computed hunks stay. The host holds its own
    /// list, so the ranges have no bound of their own. A large file ignores
    /// them: its growth is the change, and the new lines take the label.
    #[must_use]
    pub fn with_ranges(mut self, ranges: Vec<SourceLineRange>) -> Self {
        self.ranges = ranges;
        self
    }

    /// Returns the contained path.
    #[must_use]
    pub const fn path(&self) -> &WorktreeRelativePath {
        &self.path
    }

    /// Returns the label of the source.
    #[must_use]
    pub const fn source(&self) -> &ChangeSource {
        &self.source
    }

    /// Returns the ranges in supplied order.
    #[must_use]
    pub fn ranges(&self) -> &[SourceLineRange] {
        &self.ranges
    }
}

/// What one accepted change report started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceChangeOutcome {
    /// A buffer holds the file, so its check runs through `dispatch`.
    Checking,
    /// No buffer holds the file, so it entered the change list with its label.
    Listed,
}

/// Why a change report changed no state.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum SourceChangeError {
    /// The editor no longer accepts operations.
    #[error("the editor is closed")]
    NoEditor,
}

/// What the check of one reported change found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceChangeResult {
    /// The incoming change carries the label.
    Labelled,
    /// The file held the text of the buffer, so no change took the label.
    Unchanged,
    /// The buffer opened its large file again, because the file was replaced
    /// or changed in place. No line difference of a large file exists, so no
    /// change took the label.
    Reloaded,
    /// The check could not read the file, or the buffer kept its own text.
    Failed,
}

/// The state of follow mode, so a host can draw its own indicator.
///
/// The count names the incoming changes that the user did not see yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowState {
    /// No window follows.
    Off,
    /// One window follows the newest change.
    Following {
        /// The incoming changes that the user did not see yet.
        unseen: usize,
    },
    /// A move or an edit of the user paused the follow window.
    Paused {
        /// The incoming changes that the user did not see yet.
        unseen: usize,
    },
}

impl WorktreeEditor {
    /// Names one outside change and checks its file at once.
    ///
    /// The host calls it after it wrote the file, so it does not wait for the
    /// watcher. A buffer with unsaved changes merges the change. The next
    /// outside change of the file takes the label, which `Space gp` and the
    /// change list show. Inspect [`Self::take_source_change_result`] after
    /// applying completions.
    ///
    /// ```
    /// use kvim_embed::{ChangeSource, SourceChange, SourceChangeOutcome, WorktreeEditor};
    /// use kvim_path::WorktreeRelativePath;
    /// use ratatui::layout::Rect;
    ///
    /// # let temp = tempfile::tempdir()?;
    /// # let root = temp.path();
    /// let mut editor = WorktreeEditor::builder(&root, Rect::new(0, 0, 40, 6)).open()?;
    /// let change = SourceChange::new(
    ///     WorktreeRelativePath::new("note.txt")?,
    ///     ChangeSource::new("agent")?,
    /// );
    /// assert_eq!(editor.report_source_change(change)?, SourceChangeOutcome::Listed);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn report_source_change(
        &mut self,
        change: SourceChange,
    ) -> Result<SourceChangeOutcome, SourceChangeError> {
        let ranges = change
            .ranges
            .iter()
            .map(|range| {
                TuiSourceChangeRange::new(
                    usize::try_from(range.first() - 1)
                        .expect("the published line bound fits usize"),
                    usize::try_from(range.last() - 1).expect("the published line bound fits usize"),
                )
            })
            .collect();
        let report = TuiSourceReport::new(change.path, change.source.0, ranges);
        match self.inner_mut().report_source_change(report) {
            Ok(TuiSourceReportOutcome::Checking) => Ok(SourceChangeOutcome::Checking),
            Ok(TuiSourceReportOutcome::Listed) => Ok(SourceChangeOutcome::Listed),
            Err(TuiSourceReportRefusal::NoEditor) => Err(SourceChangeError::NoEditor),
        }
    }

    /// Takes the newest result of a reported change.
    #[must_use]
    pub fn take_source_change_result(&mut self) -> Option<SourceChangeResult> {
        self.inner_mut()
            .take_source_report_result()
            .map(|result| match result {
                TuiSourceReportResult::Labelled => SourceChangeResult::Labelled,
                TuiSourceReportResult::Unchanged => SourceChangeResult::Unchanged,
                TuiSourceReportResult::Reloaded => SourceChangeResult::Reloaded,
                TuiSourceReportResult::Failed => SourceChangeResult::Failed,
            })
    }

    /// Returns the state of follow mode.
    ///
    /// The six actions of follow mode are the commands `ToggleFollow`,
    /// `NextChange`, `PreviousChange`, `ShowChange`, `MarkChangesSeen`, and
    /// `OpenChangeList`, which [`Self::command`] runs.
    #[must_use]
    pub fn follow_state(&self) -> FollowState {
        match self.inner().follow_state() {
            TuiFollowState::Off => FollowState::Off,
            TuiFollowState::Following { unseen } => FollowState::Following { unseen },
            TuiFollowState::Paused { unseen } => FollowState::Paused { unseen },
        }
    }
}
