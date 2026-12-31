//! The wait for a language server, which holds no key and has no deadline.
//!
//! A hover or definition question belongs to the place that asked. A cursor
//! move, an edit, a focus change, a newer question, a format, and `Ctrl-C`
//! withdraw it, and the servers receive `$/cancelRequest`. The findings of an
//! older text stay visible, and the statusline names them after the notice
//! delay. See `docs/language-services.md` and `docs/responsiveness.md`.

use std::time::Duration;

use kvim_core::BufferRevision;
use kvim_language::DocumentPosition;
use kvim_workspace::BufferId;

use super::waiting::WAIT_NOTICE_DELAY;
use super::{MessageLevel, Redraw, Session, document_position};
use crate::language::{
    LanguageNotice, LanguageQuery, LanguageRequest, Origin, PendingQuery, QueryPurpose,
};

/// The name of a server before the question reached one.
const UNKNOWN_SERVER: &str = "the language server";

/// One question about the symbol under the cursor.
#[derive(Clone, Copy, Debug)]
pub(super) enum PositionQuestion {
    /// Move the cursor to the definition of the symbol.
    Definition,
    /// Show the hover text of the symbol.
    Hover,
}

/// The findings of an older text that the active buffer shows.
#[derive(Clone, Copy, Debug)]
pub(super) struct OlderFindings {
    buffer: BufferId,
    revision: BufferRevision,
    /// The elapsed time of the host at which the wait for the text started.
    since: Duration,
    /// Whether the statusline names the state. A shown state stays until the
    /// findings are current, so typing never makes it flicker.
    shown: bool,
}

impl OlderFindings {
    /// Reports whether the statusline names the state for one buffer.
    pub(super) fn names(self, buffer: BufferId) -> bool {
        self.shown && self.buffer == buffer
    }
}

impl Session {
    /// Asks one question about the symbol under the cursor.
    ///
    /// The newer question replaces a waiting position question. A waiting
    /// format keeps its place, because a save waits for it.
    pub(super) fn ask_at_cursor(&mut self, question: PositionQuestion) -> Redraw {
        if self.formats_through_server() {
            self.set_message(
                "one language question is already running",
                MessageLevel::Warning,
            );
            return Redraw::Needed;
        }
        let replaced = self.drop_position_question();
        let buffer = self.active();
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return replaced;
        };
        let Some(path) = self.document_path(buffer) else {
            return self.report_language_notice(LanguageNotice::NoServer);
        };
        let text = file.text();
        let revision = text.revision();
        let position = document_position(text, self.cursor().position(text));
        let origin = Origin {
            buffer,
            window: self.windows.focused_window(),
            revision,
        };
        let (purpose, query) = match question {
            PositionQuestion::Definition => (
                QueryPurpose::Definition(position),
                LanguageQuery::Definition(position),
            ),
            PositionQuestion::Hover => (
                QueryPurpose::Hover(position),
                LanguageQuery::Hover(position),
            ),
        };
        self.language.pending = Some(PendingQuery::new(origin, purpose, path.clone()));
        self.queue_language(LanguageRequest::Query {
            buffer,
            path,
            revision,
            query,
        });
        replaced
    }

    /// Reports whether a save waits for the format of a language server.
    pub(super) fn formats_through_server(&self) -> bool {
        self.language
            .pending
            .as_ref()
            .is_some_and(|pending| pending.asked_at().is_none())
    }

    /// Withdraws a waiting position question, and removes its notice.
    pub(super) fn drop_position_question(&mut self) -> Redraw {
        if self
            .language
            .pending
            .as_ref()
            .is_none_or(|pending| pending.asked_at().is_none())
        {
            return Redraw::Skipped;
        }
        // The next wait counts its own time.
        self.wait = None;
        let notice = self
            .out
            .messages
            .message
            .as_ref()
            .is_some_and(|message| message.wait_notice);
        if notice {
            self.out.messages.message = None;
        }
        self.abandon_query().or(if notice {
            Redraw::Needed
        } else {
            Redraw::Skipped
        })
    }

    /// Withdraws a position question whose place the user left.
    pub(super) fn drop_obsolete_question(&mut self) {
        let obsolete = self.language.pending.as_ref().is_some_and(|pending| {
            pending
                .asked_at()
                .is_some_and(|position| !self.still_asks_at(pending.origin, position))
        });
        if obsolete {
            // A position question releases without a visible change.
            let _ = self.abandon_query();
        }
    }

    /// Reports whether the cursor still stands where one question was asked.
    pub(super) fn still_asks_at(&self, origin: Origin, position: DocumentPosition) -> bool {
        self.still_asks(origin)
            && self.buffers.get(origin.buffer).is_some_and(|file| {
                let text = file.text();
                document_position(text, self.cursor().position(text)) == position
            })
    }

    /// Tells the servers to stop the work of one released question.
    pub(super) fn withdraw_question(&mut self, pending: &PendingQuery) {
        if pending.is_queued() {
            self.language.drop_queued_question();
            return;
        }
        let queries = pending.unanswered();
        if !queries.is_empty() {
            self.queue_language(LanguageRequest::Withdraw {
                path: pending.path.clone(),
                queries,
            });
        }
    }

    /// Returns the notice of a waiting position question.
    pub(super) fn question_notice(&self, stops: bool) -> Option<String> {
        let what = format!("waiting for {}", self.asked_server()?);
        Some(if stops {
            format!("{what}; Ctrl-C stops waiting")
        } else {
            what
        })
    }

    /// Stops the wait for a position question, as `Ctrl-C` does.
    pub(super) fn stop_question(&mut self, stops: bool) -> Option<Redraw> {
        if !stops {
            return None;
        }
        let server = self.asked_server()?;
        // The message below replaces the notice of this wait.
        let _ = self.drop_position_question();
        self.set_message(format!("stopped waiting for {server}"), MessageLevel::Info);
        Some(Redraw::Needed)
    }

    /// Returns the name of the server that a position question waits for.
    fn asked_server(&self) -> Option<&'static str> {
        let pending = self.language.pending.as_ref()?;
        pending.asked_at()?;
        Some(
            pending
                .unanswered()
                .first()
                .map_or(UNKNOWN_SERVER, |query| query.server.server()),
        )
    }

    /// Starts, shows, or ends the state of findings that describe an older text.
    ///
    /// The state appears after the notice delay without a newer text, so an
    /// answer that follows a key shows nothing.
    pub(super) fn refresh_older_findings(&mut self) -> Redraw {
        let buffer = self.active();
        let behind = self.buffers.get(buffer).and_then(|file| {
            let revision = file.text().revision();
            self.language
                .report_owed(buffer, revision)
                .then_some(revision)
        });
        let was_shown = self.older_findings.is_some_and(|older| older.shown);
        let Some(revision) = behind else {
            self.older_findings = None;
            return if was_shown {
                Redraw::Needed
            } else {
                Redraw::Skipped
            };
        };
        let now = self.out.clock;
        let older = match self.older_findings {
            Some(older)
                if older.buffer == buffer && (older.shown || older.revision == revision) =>
            {
                older
            }
            _ => OlderFindings {
                buffer,
                revision,
                since: now,
                shown: false,
            },
        };
        let shown = older.shown || now.saturating_sub(older.since) >= WAIT_NOTICE_DELAY;
        self.older_findings = Some(OlderFindings { shown, ..older });
        if shown == was_shown {
            return Redraw::Skipped;
        }
        self.note_redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Returns the time at which the state of older findings appears.
    pub(super) fn older_findings_deadline(&self) -> Option<Duration> {
        self.older_findings
            .filter(|older| !older.shown)
            .map(|older| older.since.saturating_add(WAIT_NOTICE_DELAY))
    }
}
