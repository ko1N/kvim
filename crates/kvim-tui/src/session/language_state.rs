//! The end of a language question that no answer completes, the load state of a
//! server, and the report of a saved file.

use std::sync::Arc;

use kvim_language::{LanguageRequestId, LanguageServerId, LspError, ServerLoad};
use kvim_workspace::BufferId;

use super::file_ops::save::FormatBeforeSave;
use super::{MessageLevel, Redraw, Session};
use crate::language::{Answer, LanguageRequest, PendingQuery, QueryPurpose};

/// The answer of a question that a loading server answered with nothing.
const SERVER_LOADING_NOTE: &str = "the language server is still loading";

impl Session {
    /// Ends the question of one request that the session could not answer.
    pub(super) fn end_failed_question(
        &mut self,
        server: LanguageServerId,
        request: LanguageRequestId,
        error: &LspError,
    ) -> Redraw {
        let owned = self
            .language
            .pending
            .as_ref()
            .is_some_and(|pending| pending.owns(server, request));
        match error {
            // The document closed or opened again, so the question describes
            // text that the server dropped. A save still waits for its format
            // of the same buffer version, and its report names the failure.
            LspError::StaleVersion => {
                let saves = self.language.pending.as_ref().is_some_and(|pending| {
                    matches!(pending.purpose, QueryPurpose::FormatBeforeSave(_))
                        && self.answers_current_buffer(pending.origin, pending.origin.revision)
                });
                match (owned, saves) {
                    (false, _) => Redraw::Skipped,
                    (true, true) => self.answer_query(server, request, None, Answer::Empty),
                    (true, false) => self.abandon_query(),
                }
            }
            // The editor withdrew the request, or a newer one replaced it.
            LspError::Cancelled if owned => self.abandon_query(),
            LspError::Cancelled => Redraw::Skipped,
            // The session reports its own end.
            LspError::Stopped => self.answer_query(server, request, None, Answer::Empty),
            // A loading server refuses a question, which the answer names.
            LspError::Response { .. } if self.language.loading.contains(&server) => {
                self.answer_query(server, request, None, Answer::Empty)
            }
            _ => {
                let redraw = self.answer_query(server, request, None, Answer::Empty);
                self.report_language_error(error).or(redraw)
            }
        }
    }

    /// Releases the question that no server took.
    ///
    /// A save whose formatting server is missing names that state, as a save
    /// with a missing formatter program does.
    pub(super) fn refuse_question(&mut self, error: &LspError) -> Redraw {
        if matches!(error, LspError::NotInstalled | LspError::Unavailable(_)) {
            return self.finish_without_formatter(None);
        }
        self.abandon_query()
    }

    /// Releases every answer that a server owes which is not installed.
    pub(super) fn abandon_missing_server(&mut self, server: LanguageServerId) -> Redraw {
        let formats = self.language.pending.as_ref().is_some_and(|pending| {
            matches!(pending.purpose, QueryPurpose::FormatBeforeSave(_))
                && pending.servers().any(|asked| asked == server)
        });
        if formats {
            return self.finish_without_formatter(Some(server));
        }
        self.abandon_server(server)
    }

    /// Writes the buffer of a save whose formatting server is missing.
    fn finish_without_formatter(&mut self, server: Option<LanguageServerId>) -> Redraw {
        let Some(pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        match pending.purpose {
            QueryPurpose::FormatBeforeSave(save) => self.finish_format(
                pending.origin.buffer,
                save,
                None,
                FormatBeforeSave::NotInstalled,
            ),
            QueryPurpose::Definition(_) | QueryPurpose::Hover(_) => {
                debug_assert!(server.is_none(), "only a save reaches this with a server");
                Redraw::Skipped
            }
        }
    }

    /// Records the load state of one server.
    pub(super) fn apply_server_load(
        &mut self,
        server: LanguageServerId,
        load: ServerLoad,
    ) -> Redraw {
        match load {
            ServerLoad::Loading => self.language.loading.insert(server),
            ServerLoad::Ready => self.language.loading.remove(&server),
        };
        Redraw::Skipped
    }

    /// Reports whether one server of a question still loads, so its empty answer
    /// says nothing.
    pub(super) fn still_loads(&self, pending: &PendingQuery) -> bool {
        pending
            .servers()
            .any(|server| self.language.loading.contains(&server))
    }

    /// Answers one question of a loading server.
    pub(super) fn report_loading(&mut self) -> Redraw {
        self.set_message(SERVER_LOADING_NOTE, MessageLevel::Info);
        Redraw::Needed
    }

    /// Tells the servers of one buffer that its file holds the saved text.
    pub(super) fn notify_saved(&mut self, buffer: BufferId, content: String) {
        let Some(path) = self.document_path(buffer) else {
            return;
        };
        self.queue_language(LanguageRequest::Saved {
            path,
            text: Arc::from(content),
        });
    }
}
