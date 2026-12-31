//! The path-completion walk of the session: the host entry points that hand the
//! walk to the event loop, and the viewport of the open candidate list.
//!
//! The walk state lives in `session/completion_walk.rs`. See
//! `docs/responsiveness.md`.

use kvim_workspace::{PickerRequest, PickerResult};

use crate::session::Session;
use crate::session::types::Redraw;

impl Session {
    /// Asks for the workspace walk when the line first holds a path argument.
    pub(in crate::session) fn sync_completion_walk(&mut self) {
        self.prompt
            .walk
            .sync(self.prompt.line.as_ref(), &self.env.root);
    }

    /// Takes the workspace walk that the open command line asked for.
    ///
    /// The session walks no directory, so the event loop hands the request to
    /// the bounded worker service. The command line keeps every key while the
    /// walk runs. See `docs/responsiveness.md`.
    pub fn take_completion_request(&mut self) -> Option<PickerRequest> {
        self.prompt.walk.take_request()
    }

    /// Applies the finished workspace walk of the command-line completion.
    ///
    /// The list opens on the next completion key, so the result changes no
    /// visible state and requests no frame.
    #[must_use]
    pub fn apply_completion_result(&mut self, result: PickerResult) -> Redraw {
        let prompt_open = self.prompt.line.is_some();
        self.prompt.walk.apply_result(result, prompt_open)
    }

    /// Reconciles the completion viewport after selection, data, or geometry changes.
    pub(in crate::session) fn reconcile_completion(&mut self) {
        let Some(layout) = self.completion_layout() else {
            return;
        };
        let Some(prompt) = self.prompt.line.as_mut() else {
            debug_assert!(false, "the completion layout belongs to an open prompt");
            return;
        };
        prompt.reconcile_completion(layout.shown);
    }
}
