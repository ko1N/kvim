//! The idle query of the worktree editor.

use super::WorktreeEditor;

impl WorktreeEditor {
    /// Reports whether a dispatched request has not delivered its result yet.
    ///
    /// The host calls it after [`WorktreeEditor::dispatch`]. A true answer
    /// means that [`WorktreeEditor::ready`] still has a result to wait for. A
    /// false answer means that the editor waits for no background request, so
    /// the host can stop applying completions and wait for its next input.
    /// Language server answers and watcher events are not counted. They arrive
    /// by themselves and later requests follow them.
    #[must_use]
    pub fn has_outstanding_work(&self) -> bool {
        self.inner().has_outstanding_work()
    }
}
