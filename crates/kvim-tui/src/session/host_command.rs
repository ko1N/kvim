//! The command line that a host owns, and the host report of `:diagnostics`.
//!
//! A host asks for the completion of its own command line. The host report
//! reads the programs of the host off the event loop and opens as a generated
//! buffer. See `docs/embedding.md` and `docs/architecture.md`.

use std::mem;
use std::path::PathBuf;
use std::sync::Arc;

use kvim_input::CommandLineCommand;
use kvim_language::LanguageRegistry;
use kvim_path::WorktreeRoot;
use kvim_ui::WindowId;
use kvim_workspace::PickerRequest;

use super::completion_walk::CompletionWalk;
use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::HostProbeFailure;
use crate::completion::command_line_candidates;
use crate::diagnostics::{HostReportRequest, HostWorkspace};

/// The report that the message line shows while one host probe runs.
///
/// The probe reads the executable search path for every declared program, so
/// the command answers later than a command that reads editor state alone. The
/// message names that wait, and the editor stays fully usable during it. See
/// `docs/architecture.md`.
pub(super) const HOST_REPORT_RUNNING: &str =
    "the host report is running; its buffer opens when it answers";

/// The host-owned command line session, as one state.
///
/// The identity never repeats, so a closed session keeps its last identity and
/// the next open allocates the one after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostCommandSession {
    /// No host command line is open; `last` is the newest identity used.
    Closed { last: u64 },
    /// The host command line `id` is open.
    Open { id: u64 },
}

impl HostCommandSession {
    /// Opens a new session and returns its identity.
    pub(super) fn open(&mut self) -> u64 {
        let last = match *self {
            Self::Closed { last } => last,
            Self::Open { id } => id,
        };
        let id = last
            .checked_add(1)
            .expect("one editor cannot exhaust host command session identities");
        *self = Self::Open { id };
        id
    }

    /// Reports whether `session` is the open session.
    pub(super) const fn is_current(&self, session: u64) -> bool {
        matches!(*self, Self::Open { id } if id == session)
    }

    /// Closes `session` and reports whether it was the open one.
    pub(super) fn close(&mut self, session: u64) -> bool {
        if !self.is_current(session) {
            return false;
        }
        *self = Self::Closed { last: session };
        true
    }
}

/// The host command line session and the host probe of `:diagnostics`.
pub(super) struct HostCommandLine {
    /// The newest host-owned command line.
    pub(super) session: HostCommandSession,
    /// The host probe that `:diagnostics` asked for.
    pub(super) probe: HostProbe,
}

impl HostCommandLine {
    /// Creates the state of an editor that opened no host command line.
    pub(super) const fn new() -> Self {
        Self {
            session: HostCommandSession::Closed { last: 0 },
            probe: HostProbe::Unasked,
        }
    }
}

/// The host probe that the `:diagnostics` command asked for.
///
/// The state records whether one probe already runs, so a second command starts
/// no second probe and the buffer opens once for each request. The probe reads
/// the executable search path, which is filesystem work, so the event loop
/// hands the request to the bounded worker service. See
/// `docs/architecture.md`.
pub(super) enum HostProbe {
    /// No command asked for a host report.
    Unasked,
    /// One command asked for the report, and the request waits for the event
    /// loop.
    Queued {
        request: HostReportRequest,
        /// The window that asked, which shows the report.
        window: WindowId,
    },
    /// The event loop took the request, and the buffer opens when it answers.
    Running { window: WindowId },
}

impl HostProbe {
    /// Takes the queued request and records that the probe runs.
    ///
    /// The recorded state outlives the request, so a second command queues no
    /// second probe.
    pub(super) fn take_request(&mut self) -> Option<HostReportRequest> {
        match mem::replace(self, Self::Unasked) {
            Self::Queued { request, window } => {
                *self = Self::Running { window };
                Some(request)
            }
            // No command asked for a report, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Running { .. }) => {
                *self = unchanged;
                None
            }
        }
    }
}

impl HostCommandLine {
    /// Builds the walk that completes the path argument of a host line.
    ///
    /// A session that is not the open one, a zero request identity, and a line
    /// without a path argument ask for no walk.
    pub(super) fn queue_completion(
        &self,
        session: u64,
        request: u64,
        line: &str,
        root: Arc<WorktreeRoot>,
    ) -> Option<CompletionWalk> {
        if !self.session.is_current(session)
            || request == 0
            || CommandLineCommand::path_argument(line).is_none()
        {
            return None;
        }
        Some(CompletionWalk::HostQueued {
            session,
            request,
            line: line.to_owned(),
            work: PickerRequest::Files { root },
        })
    }

    /// Takes the candidates of a finished host completion out of the walk.
    ///
    /// Any other walk stays as it was.
    pub(super) fn take_completion(walk: &mut CompletionWalk) -> Option<(u64, u64, Vec<String>)> {
        let CompletionWalk::HostTaken { files: Some(_), .. } = walk else {
            return None;
        };
        let CompletionWalk::HostTaken {
            session,
            request,
            line,
            files: Some(files),
        } = mem::replace(walk, CompletionWalk::Unasked)
        else {
            unreachable!("the preceding match validates a finished host completion");
        };
        // The line of a host is no typed text, so nothing in it expands.
        Some((
            session,
            request,
            command_line_candidates(&line, &files, None),
        ))
    }

    /// Queues one host probe, unless one already waits, and names the wait.
    ///
    /// A second command reports the same state and starts no second probe.
    pub(super) fn ask_report(
        &mut self,
        languages: LanguageRegistry,
        root: PathBuf,
        window: WindowId,
        out: &mut Sinks,
    ) {
        if matches!(self.probe, HostProbe::Unasked) {
            self.probe = HostProbe::Queued {
                request: HostReportRequest::new(languages, HostWorkspace::Resolved { root }),
                window,
            };
        }
        out.message(HOST_REPORT_RUNNING, MessageLevel::Info);
    }

    /// Takes the window that shows the report, and ends the running probe.
    ///
    /// A report that reaches no running probe changes nothing.
    pub(super) fn finish_report(&mut self) -> Option<WindowId> {
        let HostProbe::Running { window } = self.probe else {
            return None;
        };
        self.probe = HostProbe::Unasked;
        Some(window)
    }

    /// Reports whether a host probe waits for its report.
    pub(super) const fn probe_waits(&self) -> bool {
        !matches!(self.probe, HostProbe::Unasked)
    }

    /// Drops the host probe that `Ctrl-C` stopped.
    ///
    /// Returns whether the event loop already took the request and must cancel
    /// its job.
    pub(super) fn stop_probe(&mut self, out: &mut Sinks) -> bool {
        let taken = matches!(self.probe, HostProbe::Running { .. });
        self.probe = HostProbe::Unasked;
        out.message("the host report was stopped", MessageLevel::Info);
        taken
    }

    /// Drops the probe that produced no report and names the failure.
    pub(super) fn abandon_probe(&mut self, failure: HostProbeFailure, out: &mut Sinks) {
        self.probe = HostProbe::Unasked;
        out.message(failure.message(), MessageLevel::Error);
    }
}

#[cfg(test)]
#[path = "host_command_tests.rs"]
mod tests;
