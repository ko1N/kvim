//! The reloads of the session: the reload that the user asks for, the reload
//! after a change on the disk, and the text that replaces a buffer.
//!
//! See the section "Reload" of `docs/files.md`.

use kvim_core::BufferRevision;
use kvim_workspace::{BufferId, FileTarget};

/// Who asked for one reload check.
///
/// A check that the user typed reports its outcome. A background check reports
/// only an external change that the editor cannot follow, so a workspace that
/// changes often never fills the message line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum ReloadOrigin {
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
pub(in crate::session) enum UnsavedText {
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
pub(in crate::session) struct PendingReload {
    /// The buffer that the outcome belongs to.
    pub(in crate::session) buffer: BufferId,
    /// The file target at the moment that the request left.
    pub(in crate::session) target: FileTarget,
    /// The buffer revision at the moment that the request left.
    pub(in crate::session) revision: BufferRevision,
    /// Whether the reload may replace unsaved text.
    pub(in crate::session) unsaved: UnsavedText,
}
