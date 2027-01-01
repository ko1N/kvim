//! The text state and the text reads of the embedded editor.

use super::EmbeddedEditor;
use crate::session::{HostTextId, HostTextRange, HostTextRefusal, HostTextResult, HostTextState};

impl EmbeddedEditor {
    /// Returns the storage, the load state, and the size of the active buffer.
    #[doc(hidden)]
    #[must_use]
    pub fn host_text_state(&self) -> HostTextState {
        self.editor.host_text_state()
    }

    /// Starts the read of one part of the active buffer.
    #[doc(hidden)]
    pub fn request_host_text(
        &mut self,
        range: HostTextRange,
    ) -> Result<HostTextId, HostTextRefusal> {
        self.editor.request_host_text(range)
    }

    /// Takes the result of the newest text read.
    #[doc(hidden)]
    pub fn take_host_text(&mut self) -> Option<HostTextResult> {
        self.editor.take_host_text()
    }
}
