//! The workspace walk of the path completion.
//!
//! A path completion reads the workspace off the event loop. The session builds
//! the request here and rejects an obsolete result. See
//! `docs/responsiveness.md`.

use std::mem;
use std::num::NonZeroU16;
use std::sync::Arc;

use kvim_input::{CommandLineCommand, PromptKind};
use kvim_ui::ListItem;
use kvim_workspace::{Candidate, PickerRequest, PickerResult};

use super::Session;
use super::types::Redraw;

/// The workspace walk that completes the path argument of one command line.
///
/// The state records whether the open command line already asked for its walk,
/// so a later character of the same line asks for no second walk. A line that
/// holds no path argument asks for nothing, and a closed line returns to
/// [`CompletionWalk::Unasked`]. See `docs/files.md`.
pub(super) enum CompletionWalk {
    /// The line asked for no walk, because it holds no path argument.
    Unasked,
    /// A host-owned line owns the walk and its facade request identity.
    HostQueued {
        session: u64,
        request: u64,
        line: String,
        work: PickerRequest,
    },
    /// A host-owned walk runs or has finished.
    HostTaken {
        session: u64,
        request: u64,
        line: String,
        files: Option<Vec<Candidate>>,
    },
    /// The line asked for the walk, and the request waits for the event loop.
    Queued(PickerRequest),
    /// The event loop took the request of the line.
    ///
    /// The files stay empty while the walk runs, and after a cancelled or timed
    /// out walk, so the completion then offers no path and the command line
    /// stays usable.
    Taken(Vec<Candidate>),
}

impl CompletionWalk {
    /// Returns the workspace files that the finished walk collected.
    pub(super) fn files(&self) -> &[Candidate] {
        match self {
            Self::Unasked | Self::Queued(_) | Self::HostQueued { .. } => &[],
            Self::Taken(files) => files,
            Self::HostTaken { files, .. } => files.as_deref().unwrap_or(&[]),
        }
    }

    /// Takes the queued request and records that the line asked for its walk.
    ///
    /// The recorded state outlives the request, so the next character of the
    /// same line queues no second walk.
    fn take_request(&mut self) -> Option<PickerRequest> {
        match mem::replace(self, Self::Taken(Vec::new())) {
            Self::Queued(request) => Some(request),
            Self::HostQueued {
                session,
                request,
                line,
                work,
            } => {
                *self = Self::HostTaken {
                    session,
                    request,
                    line,
                    files: None,
                };
                Some(work)
            }
            // The line asked for no walk, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Taken(_) | Self::HostTaken { .. }) => {
                *self = unchanged;
                None
            }
        }
    }
}

impl Session {
    /// Asks for the workspace walk when the line first holds a path argument.
    ///
    /// Most command lines take no path, so `:w`, `:q`, and a line number ask
    /// for no walk of the workspace at all. The parser owns the rule that names
    /// the command that takes a path, so the parser and the completion can
    /// never disagree about it.
    ///
    /// The state of the walk records the request of the line, so every later
    /// character of that line asks for no second walk. See `docs/files.md`.
    pub(super) fn sync_completion_walk(&mut self) {
        if !matches!(self.prompt.walk, CompletionWalk::Unasked) {
            return;
        }
        let takes_path = self.prompt.line.as_ref().is_some_and(|prompt| {
            prompt.kind == PromptKind::CommandLine
                && CommandLineCommand::path_argument(prompt.line.text()).is_some()
        });
        if !takes_path {
            return;
        }
        self.prompt.walk = CompletionWalk::Queued(PickerRequest::Files {
            root: Arc::clone(&self.env.root),
        });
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
    ///
    /// A result that reaches a closed command line changes nothing, because the
    /// user already left the line that asked for it. A line that asked for no
    /// walk holds no result either.
    #[must_use]
    pub fn apply_completion_result(&mut self, result: PickerResult) -> Redraw {
        let PickerResult::Candidates { candidates, .. } = result else {
            debug_assert!(
                false,
                "the command line asks for one workspace walk and for no preview"
            );
            return Redraw::Skipped;
        };
        if let CompletionWalk::HostTaken { files, .. } = &mut self.prompt.walk {
            *files = Some(candidates);
            return Redraw::Skipped;
        }
        // A host request that waits for a free worker replaces the walk that
        // still runs, so the result of that older walk meets a queued request
        // and changes nothing.
        debug_assert!(
            self.prompt.line.is_some()
                || matches!(
                    self.prompt.walk,
                    CompletionWalk::Unasked | CompletionWalk::HostQueued { .. }
                ),
            "the closed prompt drops the walk of the line that asked for it"
        );
        let CompletionWalk::Taken(files) = &mut self.prompt.walk else {
            return Redraw::Skipped;
        };
        *files = candidates;
        Redraw::Skipped
    }

    /// Reconciles the completion viewport after selection, data, or geometry changes.
    pub(super) fn reconcile_completion(&mut self) {
        let Some(layout) = self.completion_layout() else {
            return;
        };
        let Some(prompt) = self.prompt.line.as_mut() else {
            debug_assert!(false, "the completion layout belongs to an open prompt");
            return;
        };
        let Some(completion) = prompt.completion.as_ref() else {
            debug_assert!(false, "the completion layout belongs to an open completion");
            return;
        };
        prompt
            .completion_viewport
            .set_height_rows(u16::try_from(layout.shown).unwrap_or(u16::MAX));
        prompt.completion_viewport.reconcile(
            completion
                .candidates()
                .iter()
                .map(|_| ListItem::new(NonZeroU16::MIN)),
            Some(completion.selected_row()),
        );
    }
}
