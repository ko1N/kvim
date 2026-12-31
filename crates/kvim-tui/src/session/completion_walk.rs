//! The workspace walk of the path completion.
//!
//! A path completion reads the workspace off the event loop. The prompt state
//! builds the request here and rejects an obsolete result. See
//! `docs/responsiveness.md`.

use std::mem;
use std::sync::Arc;

use kvim_input::{CommandLineCommand, PromptKind};
use kvim_path::WorktreeRoot;
use kvim_workspace::{Candidate, PickerRequest, PickerResult};
use tokio_util::sync::CancellationToken;

use crate::completion::{
    CompletionCycle, PathRank, PathRanked, command_line_ask, ready_candidates,
};

use super::prompt::PromptLine;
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
        candidates: Option<Vec<String>>,
    },
    /// The line asked for the walk, and the request waits for the event loop.
    Queued(PickerRequest),
    /// The event loop took the request of the line.
    ///
    /// The files stay empty while the walk runs, and after a cancelled or timed
    /// out walk, so the completion then offers no path and the command line
    /// stays usable.
    Taken(Arc<[Candidate]>),
}

impl CompletionWalk {
    /// Returns the workspace files that the finished walk of the line
    /// collected.
    pub(super) fn files(&self) -> Arc<[Candidate]> {
        match self {
            Self::Taken(files) => Arc::clone(files),
            Self::Unasked | Self::Queued(_) | Self::HostQueued { .. } | Self::HostTaken { .. } => {
                Arc::new([])
            }
        }
    }

    /// Takes the queued request and records that the line asked for its walk.
    ///
    /// The recorded state outlives the request, so the next character of the
    /// same line queues no second walk.
    pub(super) fn take_request(&mut self) -> Option<CompletionWork> {
        match mem::replace(self, Self::Taken(Arc::new([]))) {
            Self::Queued(request) => Some(CompletionWork::Walk(request)),
            Self::HostQueued {
                session,
                request,
                line,
                work,
            } => {
                *self = Self::HostTaken {
                    session,
                    request,
                    candidates: None,
                };
                // The host line is known, so one worker job walks and ranks.
                Some(CompletionWork::HostWalk { walk: work, line })
            }
            // The line asked for no walk, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Taken(_) | Self::HostTaken { .. }) => {
                *self = unchanged;
                None
            }
        }
    }

    /// Asks for the workspace walk when the line first holds a path argument.
    ///
    /// Most command lines take no path, so `:w`, `:q`, and a line number ask
    /// for no walk of the workspace at all. The parser owns the rule that names
    /// the command that takes a path, so the parser and the completion can
    /// never disagree about it.
    ///
    /// The state of the walk records the request of the line, so every later
    /// character of that line asks for no second walk. See `docs/files.md`.
    pub(super) fn sync(&mut self, line: Option<&PromptLine>, root: &Arc<WorktreeRoot>) {
        if !matches!(self, Self::Unasked) {
            return;
        }
        let takes_path = line.is_some_and(|prompt| {
            prompt.kind == PromptKind::CommandLine
                && CommandLineCommand::path_argument(prompt.line.text()).is_some()
        });
        if !takes_path {
            return;
        }
        *self = Self::Queued(PickerRequest::Files {
            root: Arc::clone(root),
        });
    }

    /// Applies the finished workspace walk of the command-line completion.
    ///
    /// The list opens on the next completion key, so the result changes no
    /// visible state and requests no frame. `prompt_open` tells whether a
    /// prompt line is open now.
    ///
    /// A result that reaches a closed command line changes nothing, because the
    /// user already left the line that asked for it. A line that asked for no
    /// walk holds no result either.
    pub(super) fn apply_result(&mut self, result: PickerResult, prompt_open: bool) -> Redraw {
        let PickerResult::Candidates { candidates, .. } = result else {
            debug_assert!(
                false,
                "the command line asks for one workspace walk and for no preview"
            );
            return Redraw::Skipped;
        };
        if matches!(self, Self::HostTaken { .. }) {
            debug_assert!(false, "a host walk answers with its ranked candidates");
            return Redraw::Skipped;
        }
        // A host request that waits for a free worker replaces the walk that
        // still runs, so the result of that older walk meets a queued request
        // and changes nothing.
        debug_assert!(
            prompt_open || matches!(self, Self::Unasked | Self::HostQueued { .. }),
            "the closed prompt drops the walk of the line that asked for it"
        );
        let Self::Taken(files) = self else {
            return Redraw::Skipped;
        };
        *files = candidates;
        Redraw::Skipped
    }

    /// Applies the ranked candidates of a host walk.
    pub(super) fn apply_host(&mut self, ranked: Vec<String>) -> Redraw {
        if let Self::HostTaken { candidates, .. } = self {
            *candidates = Some(ranked);
        }
        Redraw::Skipped
    }
}

/// One completion job of the worker service.
#[derive(Debug)]
pub enum CompletionWork {
    /// The walk of the open command line.
    Walk(PickerRequest),
    /// The walk of a host line and the rank of its candidates.
    HostWalk {
        /// The walk of the workspace.
        walk: PickerRequest,
        /// The line of the host, which the rank completes.
        line: String,
    },
    /// The rank of the typed path of the open command line.
    Rank(PathRank),
}

/// The answer of one [`CompletionWork`].
#[derive(Debug)]
pub enum CompletionDone {
    /// The files of the walk of the open command line.
    Walk(PickerResult),
    /// The candidates of a host line.
    HostWalk(Vec<String>),
    /// The candidates of one rank of the open command line.
    Rank(PathRanked),
}

impl CompletionWork {
    /// Runs the job. The call blocks, so run it on the worker service only.
    #[must_use]
    pub fn run(self, cancellation: &CancellationToken) -> CompletionDone {
        match self {
            Self::Walk(walk) => CompletionDone::Walk(walk.run(cancellation)),
            Self::HostWalk { walk, line } => {
                let PickerResult::Candidates { candidates, .. } = walk.run(cancellation) else {
                    return CompletionDone::HostWalk(Vec::new());
                };
                // The line of a host is no typed text, so nothing in it
                // expands. The job runs on the worker, so it ranks here.
                let ask = command_line_ask(&line, &candidates, None, CompletionCycle::Next);
                CompletionDone::HostWalk(ready_candidates(ask))
            }
            Self::Rank(rank) => CompletionDone::Rank(rank.run(cancellation)),
        }
    }
}

/// The ranks of the open command line: the newest identity and the queued job.
///
/// A newer completion key replaces the queued rank, and the event loop cancels
/// the running one. An answer of an older identity changes nothing.
#[derive(Debug, Default)]
pub(super) struct PathRanks {
    /// The identity of the newest rank, which the next answer must carry.
    pub(super) waiting: Option<u64>,
    /// The last identity that a rank received.
    issued: u64,
    /// The rank that waits for the event loop.
    queued: Option<PathRank>,
}

impl PathRanks {
    /// Queues one rank under a new identity.
    pub(super) fn queue(&mut self, mut rank: PathRank) {
        self.issued = self.issued.wrapping_add(1);
        rank.id = self.issued;
        self.waiting = Some(self.issued);
        self.queued = Some(rank);
    }

    /// Takes the queued rank.
    pub(super) const fn take(&mut self) -> Option<PathRank> {
        self.queued.take()
    }

    /// Forgets every rank, because the line that asked closed.
    pub(super) fn clear(&mut self) {
        self.waiting = None;
        self.queued = None;
    }
}
