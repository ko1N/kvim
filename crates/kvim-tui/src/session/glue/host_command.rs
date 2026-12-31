//! The `impl Session` part of the host command line: the host entry points,
//! the generated buffer of the host report, and the probe commands.

use kvim_core::TextBuffer;
use kvim_ui::WindowId;
use kvim_workspace::FileBuffer;

use crate::diagnostics::{HOST_BUFFER_NAME, HostReportRequest};
use crate::session::Session;
use crate::session::host_command::HostCommandLine;
use crate::session::messages::MessageLevel;
use crate::session::pickers::CompletionWalk;
use crate::session::types::{HostProbeFailure, Redraw};

impl Session {
    /// Queues one host-owned path completion without owning its line editing.
    pub fn request_host_command_completion(
        &mut self,
        session: u64,
        request: u64,
        line: &str,
    ) -> bool {
        let Some(walk) = self.host.queue_completion(
            session,
            request,
            line,
            std::sync::Arc::clone(&self.env.root),
        ) else {
            return false;
        };
        self.prompt.walk = walk;
        true
    }

    /// Takes one completed host-owned command completion.
    pub fn take_host_command_completion(&mut self) -> Option<(u64, u64, Vec<String>)> {
        HostCommandLine::take_completion(&mut self.prompt.walk)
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
    pub(in crate::session) fn open_generated(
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
    pub(in crate::session) fn open_diagnostics(&mut self) -> Redraw {
        let root = self.sidebar.tree.tree().root().to_path_buf();
        self.host.ask_report(
            self.analysis.languages,
            root,
            self.windows.focused_window(),
            &mut self.out,
        );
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
        let Some(window) = self.host.finish_report() else {
            return Redraw::Skipped;
        };
        // The probe answered, so the note that named the wait is stale.
        let cleared = self.clear_message();
        self.open_generated(HOST_BUFFER_NAME, report, window)
            .or(cleared)
    }

    /// Reports whether a host probe waits for its report.
    pub(in crate::session) const fn host_probe_waits(&self) -> bool {
        self.host.probe_waits()
    }

    /// Drops the host probe that `Ctrl-C` stopped. A report that arrives later
    /// reaches no running probe, so it changes nothing.
    ///
    /// Returns whether the event loop already took the request and must cancel
    /// its job.
    pub(in crate::session) fn stop_host_probe(&mut self) -> bool {
        self.host.stop_probe(&mut self.out)
    }

    /// Reports that one host probe produced no report.
    ///
    /// The user asked for the report, so the failure reaches the message line
    /// and the next `:diagnostics` starts a fresh probe.
    #[must_use]
    pub fn abandon_host_request(&mut self, failure: HostProbeFailure) -> Redraw {
        self.host.abandon_probe(failure, &mut self.out);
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
