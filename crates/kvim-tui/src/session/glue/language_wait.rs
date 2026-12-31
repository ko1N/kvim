//! The `impl Session` part of the wait for a language server: the question at
//! the cursor, its withdrawal and its notice, and the delegates to
//! [`LanguageWait`](crate::session::language_wait::LanguageWait).

use std::time::Duration;

use kvim_language::DocumentPosition;

use crate::language::{
    LanguageNotice, LanguageQuery, LanguageRequest, Origin, PendingQuery, QueryPurpose,
};
use crate::session::language_wait::PositionQuestion;
use crate::session::{MessageLevel, Redraw, Session, document_position};

/// The name of a server before the question reached one.
const UNKNOWN_SERVER: &str = "the language server";

impl Session {
    /// Asks one question about the symbol under the cursor.
    ///
    /// The newer question replaces a waiting position question. A waiting
    /// format keeps its place, because a save waits for it.
    pub(in crate::session) fn ask_at_cursor(&mut self, question: PositionQuestion) -> Redraw {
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
    pub(in crate::session) fn formats_through_server(&self) -> bool {
        self.language
            .pending
            .as_ref()
            .is_some_and(|pending| pending.asked_at().is_none())
    }

    /// Withdraws a waiting position question, and removes its notice.
    pub(in crate::session) fn drop_position_question(&mut self) -> Redraw {
        if self
            .language
            .pending
            .as_ref()
            .is_none_or(|pending| pending.asked_at().is_none())
        {
            return Redraw::Skipped;
        }
        // The next wait counts its own time.
        let notice = self.language_wait.end_wait(&mut self.out);
        self.abandon_query().or(if notice {
            Redraw::Needed
        } else {
            Redraw::Skipped
        })
    }

    /// Withdraws a position question whose place the user left.
    pub(in crate::session) fn drop_obsolete_question(&mut self) {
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
    pub(in crate::session) fn still_asks_at(
        &self,
        origin: Origin,
        position: DocumentPosition,
    ) -> bool {
        self.still_asks(origin)
            && self.buffers.get(origin.buffer).is_some_and(|file| {
                let text = file.text();
                document_position(text, self.cursor().position(text)) == position
            })
    }

    /// Tells the servers to stop the work of one released question.
    pub(in crate::session) fn withdraw_question(&mut self, pending: &PendingQuery) {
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
    pub(in crate::session) fn question_notice(&self, stops: bool) -> Option<String> {
        let what = format!("waiting for {}", self.asked_server()?);
        Some(if stops {
            format!("{what}; Ctrl-C stops waiting")
        } else {
            what
        })
    }

    /// Stops the wait for a position question, as `Ctrl-C` does.
    pub(in crate::session) fn stop_question(&mut self, stops: bool) -> Option<Redraw> {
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
    pub(in crate::session) fn refresh_older_findings(&mut self) -> Redraw {
        let buffer = self.active();
        let behind = self.buffers.get(buffer).and_then(|file| {
            let revision = file.text().revision();
            self.language
                .report_owed(buffer, revision)
                .then_some(revision)
        });
        self.language_wait
            .refresh_older(buffer, behind, &mut self.out)
    }

    /// Returns the time at which the state of older findings appears.
    pub(in crate::session) fn older_findings_deadline(&self) -> Option<Duration> {
        self.language_wait.older_deadline()
    }

    /// Shows or removes the notice of a wait, after one transition.
    pub(in crate::session) fn refresh_wait_notice(&mut self) -> Redraw {
        let text = self.waiting_notice();
        self.language_wait.refresh_notice(text, &mut self.out)
    }

    /// Returns the time at which the notice of the running wait appears.
    pub(in crate::session) fn wait_deadline(&self) -> Option<Duration> {
        self.language_wait.deadline()
    }

    /// Closes the open float and reports whether one was open.
    pub(in crate::session) fn close_float(&mut self) -> Redraw {
        self.language_wait.close_float()
    }
}
