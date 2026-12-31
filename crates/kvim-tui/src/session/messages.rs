//! The message line and the editor log of the session.
//!
//! Each report reaches the message line and the bounded log. The log also takes
//! the reports that reach no message line. See `docs/windows.md`.

use std::path::Path;

use kvim_core::TextBuffer;
use kvim_editor::CommandOutcome;
use kvim_input::WhichKeyRow;
use kvim_language::{LanguageServerId, ServerReport};

use super::Session;
use super::types::Redraw;
use crate::log::EditorLog;
use crate::log::{LOG_BUFFER_NAME, LogSource};
use crate::notify::NotificationBoard;

/// The message line, the log, the which-key rows, and the notifications.
pub(super) struct Messages {
    /// The message that the message line shows.
    pub(super) message: Option<Message>,
    /// The bounded history of every report that the editor made.
    ///
    /// The message line keeps one message, so a replaced message would be gone
    /// without this log. `:logs` opens one snapshot of it as a buffer. See
    /// `docs/windows.md`.
    pub(super) log: EditorLog,
    /// The rows of the private which-key overlay.
    pub(super) which_key: Option<Vec<WhichKeyRow>>,
    /// Whether this session derives and paints its private which-key overlay.
    pub(super) embedded_which_key: bool,
    /// The progress of every language server and every mirrored message.
    pub(super) notifications: NotificationBoard,
}

impl Messages {
    /// Creates the state of an editor that reported nothing.
    pub(super) fn new(embedded_which_key: bool) -> Self {
        Self {
            message: None,
            log: EditorLog::default(),
            which_key: None,
            embedded_which_key,
            notifications: NotificationBoard::default(),
        }
    }
}

/// The severity of one message-line entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageLevel {
    /// The editor rejected a command.
    Error,
    /// The command succeeded, but the result needs attention.
    Warning,
    /// The message reports a normal result.
    Info,
}

/// Returns the report of one failed file operation.
///
/// The reason comes before the path, so a narrow message line shows the reason
/// even when a long path continues on more rows.
pub(super) fn failure_text(verb: &str, reason: impl std::fmt::Display, path: &str) -> String {
    let reason = reason.to_string();
    // A hint after the reason stays last, so the path follows the reason itself.
    match reason.split_once("; ") {
        Some((head, hint)) => format!("cannot {verb}: {head} ({path}); {hint}"),
        None => format!("cannot {verb}: {reason} ({path})"),
    }
}

/// Returns the line count and the byte count that a load reports.
///
/// An empty file reports `0L, 0B`, as Neovim does (D-007), so the count uses the
/// logical length, which is zero only for a buffer that holds no line.
pub(super) fn file_counts(text: &TextBuffer) -> (usize, usize) {
    let bytes = text.logical_len_bytes();
    let lines = if bytes == 0 { 0 } else { text.line_count() };
    (lines, bytes)
}

/// One message-line entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Message {
    /// The text of the message. It has no length bound: the message line wraps
    /// it and ends a full screen with a mark that names `:logs` (D-016).
    pub(crate) text: String,
    /// The severity of the message.
    pub(crate) level: MessageLevel,
    /// Whether the message reports a finished save, which a normal language
    /// state never replaces.
    pub(super) save_report: bool,
    /// Whether this is an error that no key followed yet.
    pub(super) unread: bool,
    /// Whether the message names a running wait, and ends with it.
    pub(super) wait_notice: bool,
}

impl Message {
    /// Creates a message.
    fn new(text: impl Into<String>, level: MessageLevel) -> Self {
        Self {
            text: text.into(),
            level,
            save_report: false,
            unread: level == MessageLevel::Error,
            wait_notice: false,
        }
    }

    pub(super) const fn is_unread(&self) -> bool {
        self.unread
    }

    pub(super) const fn is_wait_notice(&self) -> bool {
        self.wait_notice
    }

    /// Returns the text of the message.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the severity of the message.
    #[must_use]
    pub const fn level(&self) -> MessageLevel {
        self.level
    }
}

impl Session {
    /// Returns a path as a message shows it, with the home directory as `~`
    /// (D-007).
    pub(super) fn shown_path(&self, path: &Path) -> String {
        if let Some(home) = self.home_directory.as_deref()
            && let Ok(rest) = path.strip_prefix(home)
        {
            if rest.as_os_str().is_empty() {
                return "~".to_owned();
            }
            return format!("~/{}", rest.display());
        }
        path.display().to_string()
    }

    /// Returns the last message, or `None` while the line is empty.
    #[must_use]
    pub fn message(&self) -> Option<&Message> {
        self.messages.message.as_ref()
    }

    /// Opens one snapshot of the editor log in a new buffer.
    ///
    /// The snapshot is a value, so the buffer never changes while it is open,
    /// and an edit of that buffer changes no entry. A second call opens a
    /// second buffer that holds the log of that later moment. The call reads
    /// editor state only, so it performs no filesystem work. See
    /// `docs/windows.md`.
    pub(super) fn open_log(&mut self) -> Redraw {
        let snapshot = self.messages.log.snapshot();
        self.open_generated(LOG_BUFFER_NAME, &snapshot, self.windows.focused_window())
    }

    /// Records one report about the server process in the editor log.
    ///
    /// The report changes no visible state, so it needs no redraw. The message
    /// line reports exactly what it reports without the log. See
    /// `docs/windows.md`.
    pub(super) fn record_server_report(
        &mut self,
        server: LanguageServerId,
        report: &ServerReport,
    ) -> Redraw {
        match report {
            ServerReport::Started => self.record_server(server, MessageLevel::Info, "started"),
            // A healthy server writes notes while it runs, so its text is no
            // failure by itself. The lifecycle entry beside it carries the
            // severity of the state.
            ServerReport::Output(text) => self.record_server(server, MessageLevel::Info, text),
            ServerReport::OutputBound => self.record_server(
                server,
                MessageLevel::Warning,
                "wrote more than the editor records; the log holds no further output of this attempt",
            ),
            ServerReport::CleanupFailed(error) => {
                self.record_server(server, MessageLevel::Warning, &error.to_string())
            }
        }
        Redraw::Skipped
    }

    /// Records one language-server entry in the editor log.
    ///
    /// The entry names the adapter and the server, because one language runs
    /// several servers and a reader must know which server made the report.
    pub(super) fn record_server(
        &mut self,
        server: LanguageServerId,
        level: MessageLevel,
        text: &str,
    ) {
        self.messages.log.record(
            self.clock,
            LogSource::LanguageServer,
            level,
            &format!("{}/{} {text}", server.adapter(), server.server()),
        );
    }

    /// Writes one warning of the host into the editor log.
    pub(crate) fn record_warning(&mut self, message: &str) {
        self.messages.log.record(
            self.clock,
            LogSource::MessageLine,
            MessageLevel::Warning,
            message,
        );
    }

    /// Records the outcome of one background job in the editor log.
    ///
    /// The job reached no message line, so the log is the one place that holds
    /// the outcome. The entry names the job first and the outcome second, and
    /// it stays one line. See `docs/responsiveness.md`.
    pub(crate) fn record_job(&mut self, job: &str, level: MessageLevel, outcome: &str) {
        self.messages.log.record(
            self.clock,
            LogSource::BackgroundJob,
            level,
            &format!("{job} {outcome}"),
        );
    }

    /// Reports one command outcome on the message line.
    pub(super) fn report(&mut self, outcome: CommandOutcome) -> Redraw {
        match outcome {
            CommandOutcome::RegisterEmpty => {
                self.set_message("the register is empty", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::HistoryExhausted => {
                self.set_message("no further change", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::SearchMissed => {
                self.set_message("no match", MessageLevel::Warning);
                Redraw::Needed
            }
            CommandOutcome::Rejected => {
                self.set_message(
                    "the result would pass the buffer size limit; nothing changed",
                    MessageLevel::Error,
                );
                Redraw::Needed
            }
            CommandOutcome::RegisterRejected => {
                self.set_message(
                    "the register would pass its size limit; nothing changed",
                    MessageLevel::Error,
                );
                Redraw::Needed
            }
            CommandOutcome::Changed | CommandOutcome::Applied => Redraw::Needed,
            // An aborted operator and an unhandled command leave the visible
            // state as it was.
            CommandOutcome::OperatorAborted | CommandOutcome::Unhandled => Redraw::Skipped,
        }
    }

    /// Replaces the message line.
    /// Sets the report of a finished save.
    pub(super) fn set_save_report(&mut self, text: impl Into<String>, level: MessageLevel) {
        self.set_message(text, level);
        if let Some(message) = &mut self.messages.message {
            message.save_report = true;
        }
    }

    pub(super) fn set_message(&mut self, text: impl Into<String>, level: MessageLevel) {
        // The message line and the statusline own every editor report. The
        // notification overlay carries language server progress alone, so an
        // ordinary report never reaches a second surface. See
        // `docs/language-services.md`.
        let message = Message::new(text, level);
        // Every message reaches the message line through this one call, so the
        // log holds every message, including one that another message replaces.
        // See `docs/windows.md`.
        self.messages
            .log
            .record(self.clock, LogSource::MessageLine, level, message.text());
        self.messages.message = Some(message);
    }

    /// Empties the message line and reports whether it held a message.
    pub(super) fn clear_message(&mut self) -> Redraw {
        if self.messages.message.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod tests;
