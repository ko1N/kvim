//! The idle query of the embedded editor.

use super::EmbeddedEditor;

impl EmbeddedEditor {
    /// Reports whether a dispatched request of this editor has not delivered its
    /// result yet.
    ///
    /// A host calls it after [`EmbeddedEditor::dispatch`] to learn whether
    /// [`EmbeddedEditor::recv`] still has a result to wait for.
    #[must_use]
    pub fn has_outstanding_work(&self) -> bool {
        self.driver.has_outstanding_work()
    }
}
