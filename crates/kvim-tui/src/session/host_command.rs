//! The command line that a host owns, and the host report of `:diagnostics`.
//!
//! A host asks for the completion of its own command line. The host report
//! reads the programs of the host off the event loop and opens as a generated
//! buffer. See `docs/embedding.md` and `docs/architecture.md`.

use std::mem;
use std::sync::Arc;

use kvim_core::TextBuffer;
use kvim_input::CommandLineCommand;
use kvim_ui::WindowId;
use kvim_workspace::{FileBuffer, PickerRequest};

use super::Session;
use super::messages::MessageLevel;
use super::pickers::CompletionWalk;
use super::types::{HostProbeFailure, Redraw};
use crate::completion::command_line_candidates;
use crate::diagnostics::{HOST_BUFFER_NAME, HostReportRequest, HostWorkspace};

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
    fn take_request(&mut self) -> Option<HostReportRequest> {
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

impl Session {
    /// Queues one host-owned path completion without owning its line editing.
    pub fn request_host_command_completion(
        &mut self,
        session: u64,
        request: u64,
        line: &str,
    ) -> bool {
        if !self.host.session.is_current(session)
            || request == 0
            || CommandLineCommand::path_argument(line).is_none()
        {
            return false;
        }
        self.prompt.walk = CompletionWalk::HostQueued {
            session,
            request,
            line: line.to_owned(),
            work: PickerRequest::Files {
                root: Arc::clone(&self.env.root),
            },
        };
        true
    }

    /// Takes one completed host-owned command completion.
    pub fn take_host_command_completion(&mut self) -> Option<(u64, u64, Vec<String>)> {
        let CompletionWalk::HostTaken { files: Some(_), .. } = &self.prompt.walk else {
            return None;
        };
        let CompletionWalk::HostTaken {
            session,
            request,
            line,
            files: Some(files),
        } = mem::replace(&mut self.prompt.walk, CompletionWalk::Unasked)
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

    /// Reports whether one host-owned session is current.
    pub fn host_command_session_is_current(&self, session: u64) -> bool {
        self.host.session.is_current(session)
    }

    /// Closes the addressed host-owned command line.
    pub fn close_host_command_session(&mut self, session: u64) -> bool {
        if !self.host.session.close(session) {
            return false;
        }
        self.prompt.walk = CompletionWalk::Unasked;
        true
    }

    /// Opens one generated text in a new buffer of the named window.
    ///
    /// The buffer is an ordinary scratch buffer that carries no path, so the
    /// reader edits it, searches it, and closes it as any other buffer. The
    /// caller owns the text, so this step performs no filesystem work. See
    /// `docs/windows.md`.
    pub(super) fn open_generated(
        &mut self,
        name: &str,
        snapshot: &str,
        window: WindowId,
    ) -> Redraw {
        let text = match TextBuffer::from_text(
            snapshot,
            kvim_core::BufferBytesMax::new(self.env.settings.files.max_file_bytes)
                .expect("settings are realized"),
        ) {
            Ok(text) => text,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        let buffer = FileBuffer::generated(name, text);
        let Some(id) = self.buffers.insert(buffer) else {
            self.report_buffer_limit();
            return Redraw::Needed;
        };
        self.show_loaded(window, id, None).or(Redraw::Needed)
    }

    /// Opens the host report of this machine in a new buffer.
    ///
    /// The report names every external program that kvim runs, so the probe
    /// reads the executable search path. The event loop reads no path, so the
    /// command queues one bounded job and the buffer opens when the job
    /// answers. The message line reports that the probe runs, and the editor
    /// stays fully usable while it runs. A second command reports the same
    /// state and starts no second probe. See `docs/architecture.md`.
    pub(super) fn open_diagnostics(&mut self) -> Redraw {
        if matches!(self.host.probe, HostProbe::Unasked) {
            let root = self.sidebar.tree.tree().root().to_path_buf();
            self.host.probe = HostProbe::Queued {
                request: HostReportRequest::new(
                    self.analysis.languages,
                    HostWorkspace::Resolved { root },
                ),
                window: self.windows.focused_window(),
            };
        }
        self.set_message(HOST_REPORT_RUNNING, MessageLevel::Info);
        Redraw::Needed
    }

    /// Takes the host probe that the `:diagnostics` command asked for.
    ///
    /// The session reads no executable search path, so the event loop hands the
    /// request to the bounded worker service. See `docs/responsiveness.md`.
    pub fn take_host_request(&mut self) -> Option<HostReportRequest> {
        self.host.probe.take_request()
    }

    /// Opens the finished host report in a new buffer.
    ///
    /// A report that reaches no running probe changes nothing, because the
    /// session already abandoned the request that asked for it.
    #[must_use]
    pub fn apply_host_report(&mut self, report: &str) -> Redraw {
        let HostProbe::Running { window } = self.host.probe else {
            return Redraw::Skipped;
        };
        self.host.probe = HostProbe::Unasked;
        // The probe answered, so the note that named the wait is stale.
        let cleared = self.clear_message();
        self.open_generated(HOST_BUFFER_NAME, report, window)
            .or(cleared)
    }

    /// Reports whether a host probe waits for its report.
    pub(super) const fn host_probe_waits(&self) -> bool {
        !matches!(self.host.probe, HostProbe::Unasked)
    }

    /// Drops the host probe that `Ctrl-C` stopped. A report that arrives later
    /// reaches no running probe, so it changes nothing.
    ///
    /// Returns whether the event loop already took the request and must cancel
    /// its job.
    pub(super) fn stop_host_probe(&mut self) -> bool {
        let taken = matches!(self.host.probe, HostProbe::Running { .. });
        self.host.probe = HostProbe::Unasked;
        self.set_message("the host report was stopped", MessageLevel::Info);
        taken
    }

    /// Reports that one host probe produced no report.
    ///
    /// The user asked for the report, so the failure reaches the message line
    /// and the next `:diagnostics` starts a fresh probe.
    #[must_use]
    pub fn abandon_host_request(&mut self, failure: HostProbeFailure) -> Redraw {
        self.host.probe = HostProbe::Unasked;
        self.set_message(failure.message(), MessageLevel::Error);
        Redraw::Needed
    }

    /// Reports that the editor has issued every buffer identity.
    fn report_buffer_limit(&mut self) {
        self.set_message(
            "the editor cannot issue another buffer identity",
            MessageLevel::Error,
        );
    }
}

#[cfg(test)]
#[path = "host_command_tests.rs"]
mod tests;
