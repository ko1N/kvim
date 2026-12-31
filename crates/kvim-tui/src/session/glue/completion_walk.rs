//! The path-completion walk of the session: the host entry points that hand the
//! walk to the event loop, and the viewport of the open candidate list.
//!
//! The walk state lives in `session/completion_walk.rs`. See
//! `docs/responsiveness.md`.

use kvim_workspace::PickerResult;

use crate::session::Session;
use crate::session::completion_walk::{CompletionDone, CompletionWork};
use crate::session::types::Redraw;

impl Session {
    /// Takes the workspace walk or the rank that the open command line asked
    /// for.
    ///
    /// The session walks no directory and ranks no walk, so the event loop
    /// hands the request to the bounded worker service. The command line keeps
    /// every key while the job runs. See `docs/responsiveness.md`.
    pub fn take_completion_request(&mut self) -> Option<CompletionWork> {
        if let Some(walk) = self.prompt.walk.take_request() {
            return Some(walk);
        }
        // A rank of a closed line has nobody to answer.
        self.prompt.line.as_ref()?;
        self.prompt.ranks.take().map(CompletionWork::Rank)
    }

    /// Applies one finished completion job.
    #[must_use]
    pub fn apply_completion_work(&mut self, done: CompletionDone) -> Redraw {
        match done {
            CompletionDone::Walk(result) => self.apply_completion_result(result),
            CompletionDone::HostWalk(candidates) => self.prompt.walk.apply_host(candidates),
            CompletionDone::Rank(ranked) => {
                let redraw = self.prompt.apply_rank(ranked);
                self.reconcile_completion();
                redraw
            }
        }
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
