//! The saves of the session: one buffer, a copy at a typed path, every
//! modified buffer, and the format that runs before a save.
//!
//! See `docs/files.md` and `docs/language-services.md`.

use std::path::PathBuf;

use kvim_language::{FormatterFailure, FormatterFault};
use kvim_workspace::{BufferId, FileIdentity, FilePath, SaveIntent};

use crate::session::messages::MessageLevel;

/// The step that a waiting save starts with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveStep {
    /// The save formats first when its buffer asks.
    Format(SaveIntent),
    /// No format runs, or it already ended with this state.
    Write(FormatBeforeSave, SaveGoal),
}

/// What one save writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveGoal {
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
/// that still wait for their save. The queue holds one entry for each loaded
/// buffer at most, so it needs no bound of its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaveAllRun {
    /// The buffers that still wait for their save, in queue order.
    pub(in crate::session) remaining: Vec<BufferId>,
    /// The buffers that the run wrote.
    pub(in crate::session) written: usize,
    /// The writes that failed. The run goes on past each one, as in Neovim.
    pub(in crate::session) failures: Option<RunFailures>,
    /// The modified buffers that hold no file name, so the run skips them.
    pub(in crate::session) unnamed: usize,
    /// The refusals that each write passes over.
    pub(in crate::session) intent: SaveIntent,
    /// What follows the run.
    pub(in crate::session) end: RunEnd,
}

/// The failed writes of one run. The editor log holds the text of each one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) struct RunFailures {
    /// The message of the first failure.
    pub(in crate::session) first: String,
    /// The number of later failures.
    pub(in crate::session) others: usize,
}

impl SaveAllRun {
    /// Creates the run over the modified buffers that hold a file name.
    ///
    /// `unnamed` counts the modified buffers that hold none, so the run skips
    /// them and its report names them.
    pub(in crate::session) const fn new(
        remaining: Vec<BufferId>,
        unnamed: usize,
        intent: SaveIntent,
        end: RunEnd,
    ) -> Self {
        Self {
            remaining,
            written: 0,
            failures: None,
            unnamed,
            intent,
            end,
        }
    }

    pub(in crate::session) fn record_failure(&mut self, message: &str) {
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
    pub(in crate::session) const fn is_incomplete(&self) -> bool {
        self.failures.is_some() || self.unnamed > 0
    }

    /// Returns the report of the complete run, or `None` when it has nothing to
    /// say.
    pub(in crate::session) fn report(&self) -> Option<String> {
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
pub(in crate::session) enum RunEnd {
    /// The editor stays, as for `:wa`.
    Stay,
    /// The editor quits as `:qa` does, as for `:wqa`. Input waits for such a
    /// run (D-017).
    Quit,
}

/// Whether one save of a write of every modified buffer wrote its file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveRun {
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
pub(crate) enum FormatBeforeSave {
    /// The save reports its own result alone.
    ///
    /// The formatter produced the content that the save writes, the buffer
    /// already matched its formatter, or no format ran before this save.
    Silent,
    /// The host holds no such program, which is a normal state.
    NotInstalled,
    /// The formatter produced no usable document, for the stated cause.
    Failed(FormatterFault),
    /// The user stopped the format with `Ctrl-C`.
    Stopped,
}

impl FormatBeforeSave {
    /// Returns the state that one failed run of an external formatter leaves.
    ///
    /// An obsolete answer stays silent. The user typed while the formatter ran,
    /// and the save writes exactly the content that the user typed.
    #[must_use]
    pub(in crate::session) const fn of(failure: FormatterFailure) -> Self {
        match failure {
            FormatterFailure::NotInstalled => Self::NotInstalled,
            FormatterFailure::Failed(fault) => Self::Failed(fault),
            FormatterFailure::Obsolete => Self::Silent,
        }
    }

    /// Returns the reason that the save report names after its own result.
    #[must_use]
    pub(in crate::session) fn reason(self) -> Option<String> {
        match self {
            Self::Silent => None,
            Self::NotInstalled => Some(FORMATTER_MISSING_NOTE.to_owned()),
            Self::Failed(fault) => Some(format!("{FORMATTER_FAILED_NOTE} ({fault})")),
            Self::Stopped => Some(FORMATTER_STOPPED_NOTE.to_owned()),
        }
    }

    /// Returns the level of the save report that carries this state.
    ///
    /// A formatter that the host does not hold is a normal state, so the save
    /// keeps the level of an ordinary report. A formatter that refused the
    /// document needs attention.
    #[must_use]
    pub(in crate::session) const fn level(self) -> MessageLevel {
        match self {
            Self::Silent | Self::NotInstalled | Self::Stopped => MessageLevel::Info,
            Self::Failed(_) => MessageLevel::Warning,
        }
    }
}

/// The message that a save without a file name shows.
pub(in crate::session) const NO_FILE_NAME_NOTE: &str =
    "the buffer holds no file name; use :w <path> to name one";

/// The message that the format-on-save toggle of a buffer without a formatter
/// shows.
pub(in crate::session) const NO_FORMATTER_NOTE: &str = "no formatter serves this buffer";

/// The reason that the save report of a failed formatter run names.
pub(in crate::session) const FORMATTER_FAILED_NOTE: &str =
    "the formatter failed, so the file holds unformatted content";

/// The reason that the save report of a stopped format names.
pub(in crate::session) const FORMATTER_STOPPED_NOTE: &str =
    "the format was stopped, so the file holds unformatted content";

/// The reason that the save report of a formatter that is absent names.
pub(in crate::session) const FORMATTER_MISSING_NOTE: &str =
    "the formatter is not installed, so the file holds unformatted content";

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
