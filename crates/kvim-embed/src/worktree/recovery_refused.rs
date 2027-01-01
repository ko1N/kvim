//! The refusals of a recovery decision of the worktree editor.

use thiserror::Error;

use kvim_tui::__private::RecoveryRefused as TuiRecoveryRefused;

/// Why the file work of an accepted recovery decision changed nothing.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum WorktreeRecoveryRefused {
    /// A living editor holds the record.
    #[error("the recovery record belongs to a running editor")]
    Held,
    /// The record no longer exists.
    #[error("the recovery record no longer exists")]
    Gone,
    /// The buffer closed before the record could be restored.
    #[error("the buffer of the recovery record closed")]
    BufferClosed,
    /// A file operation failed. The editor log names it.
    #[error("the recovery record could not be changed")]
    Failed,
    /// The record holds the changes of a large file, whose file is gone or did
    /// not load completely. The changes need the file text, so the record
    /// stays (D-046).
    #[error("the file of the large recovery record is gone or did not load completely")]
    BaselineChanged,
}

impl From<TuiRecoveryRefused> for WorktreeRecoveryRefused {
    fn from(refused: TuiRecoveryRefused) -> Self {
        match refused {
            TuiRecoveryRefused::Held => Self::Held,
            TuiRecoveryRefused::Gone => Self::Gone,
            TuiRecoveryRefused::BufferClosed => Self::BufferClosed,
            TuiRecoveryRefused::Failed => Self::Failed,
            TuiRecoveryRefused::BaselineChanged => Self::BaselineChanged,
        }
    }
}
