//! The language requests of the session: the outbox of the language servers,
//! their events, the answer of a question, the diagnostics, and the edits of
//! a format.
//!
//! The session sends each request with the version of its buffer and rejects
//! an answer for an older text. See `docs/language-services.md`.

use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::Arc;

use kvim_core::{BufferRevision, EditTransaction, TextBuffer};
use kvim_editor::{EditContext, EditingState, Viewport, WindowState};
use kvim_language::{
    DiagnosticSet, DocumentPosition, FormatEdits, FormattedDocument, FormatterFailure,
    FormatterFault, LanguageEvent, LanguageOutcome, LanguageRequestId, LanguageServerId, LspError,
    content_changes, document_position,
};
use kvim_workspace::BufferId;

use super::Session;
use super::file_ops::save::{FormatBeforeSave, NO_FORMATTER_NOTE};
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::embed::{EditorAccess, Refusal};
use crate::language::{
    AcceptedQuery, Answer, DiagnosticJump, Float, FormatOnSave, LanguageNotice, LanguageRequest,
    LanguageRequestKind, Origin, PendingPosition, PendingQuery, QueryPurpose, QueryState,
    Refusal as LanguageRefusal,
};
use crate::log::LogSource;

impl Session {
    /// Sends the applied transaction of one buffer to its server.
    ///
    /// The changes come from the buffer as it was before the transaction, and
    /// they carry the version that the transaction produced. A change that the
    /// protocol cannot describe, such as an undo or a redo, opens the document
    /// again with its exact text instead.
    pub(super) fn synchronize_language(
        &mut self,
        buffer: BufferId,
        before: &TextBuffer,
        after: BufferRevision,
        applied: Option<&EditTransaction>,
    ) {
        if after == before.revision() {
            return;
        }
        let Some(path) = self.document_path(buffer) else {
            return;
        };
        if self.language.awaits_open(buffer) {
            // The queued open already carries the newest text.
            return;
        }
        let Some(transaction) = applied else {
            self.language.mark_resync(buffer);
            return;
        };
        let Ok(changes) = content_changes(before, transaction) else {
            self.language.mark_resync(buffer);
            return;
        };
        self.queue_language(LanguageRequest::Change {
            buffer,
            path,
            revision: after,
            changes,
        });
    }

    /// Takes the language request that the event loop must send.
    ///
    /// The session never speaks the protocol, so the event loop hands the
    /// request to the language services. A buffer that needs a fresh open comes
    /// first, and its request carries the exact text of the current buffer
    /// version. See `docs/language-services.md`.
    pub fn take_language_request(&mut self) -> Option<LanguageRequest> {
        if let Some(path) = self.language.take_start() {
            return Some(LanguageRequest::Start { path });
        }
        while let Some(buffer) = self.language.take() {
            if let Some(request) = self.open_request(buffer) {
                return Some(request);
            }
        }
        self.language.take_queued()
    }

    /// Reports how the language services answered one dispatched request.
    ///
    /// The services assign the identity of a query, and the session records it
    /// so a later answer reaches the question that asked for it. A refused
    /// synchronization can leave one server copy behind the buffer, so the
    /// answer names the request that it belongs to.
    #[must_use]
    pub fn apply_language_dispatch(
        &mut self,
        request: &LanguageRequest,
        result: Result<Vec<AcceptedQuery>, LspError>,
    ) -> Redraw {
        if let LanguageRequest::Close { path } = request {
            // No server holds the document from here.
            self.language.end_route(path);
        }
        match result {
            Ok(accepted) => {
                if request.kind() != LanguageRequestKind::Query {
                    return Redraw::Skipped;
                }
                let Some(pending) = self.language.pending.as_mut() else {
                    return Redraw::Skipped;
                };
                debug_assert!(
                    !accepted.is_empty(),
                    "the language services name the identity of every accepted question"
                );
                pending.accept(accepted);
                Redraw::Skipped
            }
            Err(error) => {
                let redraw = self.report_language_error(&error);
                match request.kind() {
                    LanguageRequestKind::Query => self.refuse_question(&error).or(redraw),
                    LanguageRequestKind::Synchronization => {
                        self.repair_document(request, &error).or(redraw)
                    }
                }
            }
        }
    }

    /// Opens one document again after a running session dropped its request.
    ///
    /// The session holds a copy of that document, and the dropped request
    /// leaves that copy behind the buffer. A drifted copy answers with
    /// diagnostics on the wrong lines, and it computes an edit against text
    /// that the buffer no longer holds. The fresh open carries the complete
    /// text of the current buffer version, and it supersedes every queued
    /// change of that buffer.
    ///
    /// Every other refusal names a state where no session holds a copy, so
    /// nothing drifted and nothing opens again. See
    /// `docs/language-services.md`.
    fn repair_document(&mut self, request: &LanguageRequest, error: &LspError) -> Redraw {
        if LanguageRefusal::of(error) == LanguageRefusal::NoCopyHeld {
            return Redraw::Skipped;
        }
        let Some(buffer) = request.buffer() else {
            // A close names one path that no buffer holds any longer, so no
            // fresh open repairs that copy.
            return Redraw::Skipped;
        };
        self.language.mark_resync(buffer);
        self.set_message(
            "the language server queue is full; the editor opens the buffer again",
            MessageLevel::Warning,
        );
        Redraw::Needed
    }

    /// Applies one typed result of the language services.
    ///
    /// Every result passes the buffer-revision gate before it changes visible
    /// state, so an obsolete answer never reaches the screen.
    #[must_use]
    pub fn apply_language_event(&mut self, event: LanguageEvent) -> Redraw {
        let server = event.server;
        match event.outcome {
            LanguageOutcome::Diagnostics(set) => self.publish_diagnostics(server, set),
            LanguageOutcome::Progress(report) => self.messages.notifications.report(
                server,
                &report,
                self.clock,
                self.settings.notifications,
            ),
            LanguageOutcome::Definition {
                request,
                revision,
                locations,
            } => self.answer_query(
                server,
                request,
                Some(revision),
                Answer::Definition(locations),
            ),
            LanguageOutcome::Hover {
                request,
                revision,
                markup,
            } => self.answer_query(
                server,
                request,
                Some(revision),
                markup.map_or(Answer::Empty, Answer::Hover),
            ),
            LanguageOutcome::Formatting { request, edits } => {
                self.answer_query(server, request, None, Answer::Formatting(edits))
            }
            LanguageOutcome::Failed {
                request: Some(request),
                error,
            } => self.end_failed_question(server, request, &error),
            // A session failure carries no request, so every question that the
            // failed server took loses its answer.
            LanguageOutcome::Failed {
                request: None,
                error,
            } => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Error, &format!("failed: {error}"));
                // The server is down until a file of its language loads, so
                // its findings describe nothing that still runs.
                self.language.forget_findings_of(server);
                let redraw = self.abandon_server(server);
                self.report_language_error(&error)
                    .or(redraw)
                    .or(Redraw::Needed)
            }
            LanguageOutcome::Refused { error } => {
                self.record_server(server, MessageLevel::Warning, &format!("failed: {error}"));
                self.report_language_error(&error)
            }
            // Neovim shows nothing for a failed pull, so the log holds it
            // (D-007).
            LanguageOutcome::PullFailed { path, error } => {
                self.record_server(server, MessageLevel::Warning, &format!("failed: {error}"));
                if let Some(buffer) = self.buffers.find_path(&path) {
                    self.language.report_failed(buffer, server);
                }
                Redraw::Skipped
            }
            LanguageOutcome::Load(load) => self.apply_server_load(server, load),
            LanguageOutcome::Unavailable => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Info, "is not installed");
                let redraw = self.report_language_notice(LanguageNotice::NotInstalled);
                self.abandon_missing_server(server).or(redraw)
            }
            LanguageOutcome::Restarted => {
                self.language.loading.remove(&server);
                self.language.forget_server_notices();
                self.record_server(server, MessageLevel::Warning, "restarted");
                self.reopen_documents()
            }
            LanguageOutcome::Stopped => {
                self.language.loading.remove(&server);
                self.record_server(server, MessageLevel::Info, "stopped");
                let redraw = self.report_language_notice(LanguageNotice::Stopped);
                self.abandon_server(server).or(redraw)
            }
            LanguageOutcome::Reported(report) => self.record_server_report(server, &report),
        }
    }

    /// Returns the open request of one buffer, with its exact current text.
    fn open_request(&self, buffer: BufferId) -> Option<LanguageRequest> {
        let file = self.buffers.get(buffer)?;
        let path = self.document_path(buffer)?;
        let text = file.text();
        Some(LanguageRequest::Open {
            buffer,
            path,
            revision: text.revision(),
            text: Arc::from(text.to_string()),
        })
    }

    /// Queues one language request for the event loop.
    ///
    /// A full outbox means the event loop stopped draining it. Every server
    /// copy is then unreliable, so the session opens every document again
    /// instead of sending a change that describes text the server never
    /// received.
    pub(super) fn queue_language(&mut self, request: LanguageRequest) {
        if self.language.queue(request) {
            return;
        }
        debug_assert!(
            false,
            "the event loop drains the language outbox after every step"
        );
        self.language.resync_all(self.buffers.ids());
    }

    /// Opens every document again after the server restarted.
    ///
    /// The new server holds no document, and the failure of the attempt
    /// before it removed its findings.
    fn reopen_documents(&mut self) -> Redraw {
        self.language.resync_all(self.buffers.ids());
        let redraw = self.abandon_query();
        self.set_message(
            "the language server restarted; the editor opened its buffers again",
            MessageLevel::Warning,
        );
        redraw.or(Redraw::Needed)
    }

    /// Reports one normal language-service state exactly once.
    pub(super) fn report_language_notice(&mut self, notice: LanguageNotice) -> Redraw {
        if !self.language.report(notice) {
            return Redraw::Skipped;
        }
        // A normal state never takes the message line from a warning or an
        // error, and a missing server never takes it from the report of a
        // save. The log alone holds the state then.
        let missing = matches!(
            notice,
            LanguageNotice::NoServer | LanguageNotice::NotInstalled
        );
        if self.messages.message.as_ref().is_some_and(|shown| {
            shown.level != MessageLevel::Info || (missing && shown.save_report)
        }) {
            self.messages.log.record(
                self.clock,
                LogSource::MessageLine,
                MessageLevel::Info,
                notice.message(),
            );
            return Redraw::Skipped;
        }
        self.set_message(notice.message(), MessageLevel::Info);
        Redraw::Needed
    }

    /// Reports one language-service failure on the message line.
    ///
    /// A normal state reaches the line once. Every other failure is a transient
    /// warning, and the buffer stays editable in both cases.
    pub(super) fn report_language_error(&mut self, error: &LspError) -> Redraw {
        match LanguageNotice::of(error) {
            Some(notice) => self.report_language_notice(notice),
            None => {
                self.set_message(error.to_string(), MessageLevel::Warning);
                Redraw::Needed
            }
        }
    }

    /// Releases the waiting question and completes a save that waited for it.
    ///
    /// A save must never depend on a language server, so a lost formatter
    /// answer still writes the buffer content that the user typed.
    pub(super) fn abandon_query(&mut self) -> Redraw {
        let Some(pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        self.release_query(&pending)
    }

    /// Releases one question without applying an answer.
    ///
    /// A released format question describes a buffer version that the user
    /// already left, or a server that reported its own state once. The save
    /// therefore reports its own result alone.
    fn release_query(&mut self, pending: &PendingQuery) -> Redraw {
        self.withdraw_question(pending);
        match pending.purpose {
            QueryPurpose::FormatBeforeSave(save) => {
                self.finish_format(pending.origin.buffer, save, None, FormatBeforeSave::Silent)
            }
            QueryPurpose::Definition(_) | QueryPurpose::Hover(_) => Redraw::Skipped,
        }
    }

    /// Records one answer of one server for the question that the editor asked.
    ///
    /// The merge runs as soon as every server that took the question answered.
    /// An answer of an obsolete buffer version releases the complete question,
    /// because the buffer that every server described no longer exists.
    pub(super) fn answer_query(
        &mut self,
        server: LanguageServerId,
        request: LanguageRequestId,
        revision: Option<BufferRevision>,
        answer: Answer,
    ) -> Redraw {
        let Some(mut pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        if !pending.owns(server, request) {
            // The answer belongs to a question that the editor already
            // released, so it changes nothing.
            self.language.pending = Some(pending);
            return Redraw::Skipped;
        }
        if revision.is_some_and(|revision| !self.answers_current_buffer(pending.origin, revision)) {
            return self.release_query(&pending);
        }
        let state = pending.resolve(server, request, answer);
        self.settle_query(pending, state)
    }

    /// Releases every answer that one server still owes.
    ///
    /// A missing server, a stopped session, and a session failure carry no
    /// request identity. The question therefore continues with the servers that
    /// still run, and it never waits for a server that no longer answers.
    pub(super) fn abandon_server(&mut self, server: LanguageServerId) -> Redraw {
        let Some(mut pending) = self.language.pending.take() else {
            return Redraw::Skipped;
        };
        let state = pending.abandon(server);
        self.settle_query(pending, state)
    }

    /// Applies one question whose servers all answered, or keeps it waiting.
    fn settle_query(&mut self, pending: PendingQuery, state: QueryState) -> Redraw {
        match state {
            QueryState::Waiting => {
                self.language.pending = Some(pending);
                Redraw::Skipped
            }
            QueryState::Complete => self.complete_query(&pending),
        }
    }

    /// Applies the merged answer of one completed question.
    fn complete_query(&mut self, pending: &PendingQuery) -> Redraw {
        match pending.purpose {
            // The answer acts on the place that asked, so a focus, buffer,
            // text, or cursor change drops it.
            QueryPurpose::Definition(position) | QueryPurpose::Hover(position)
                if !self.still_asks_at(pending.origin, position) =>
            {
                Redraw::Skipped
            }
            QueryPurpose::Definition(_) => self.follow_definition(pending),
            QueryPurpose::Hover(_) => self.show_hover(pending),
            QueryPurpose::FormatBeforeSave(save) => {
                let (redraw, format) = match pending.formatting() {
                    Some(edits) => (
                        self.apply_format_edits(pending.origin.buffer, edits),
                        FormatBeforeSave::Silent,
                    ),
                    // A save must never depend on a language server, so a lost
                    // formatter answer still writes the buffer content. The
                    // save report names that the file holds that content.
                    None => (
                        Redraw::Skipped,
                        FormatBeforeSave::Failed(FormatterFault::NoAnswer),
                    ),
                };
                self.finish_format(pending.origin.buffer, save, None, format)
                    .or(redraw)
            }
        }
    }

    /// Reports whether the window and the buffer that asked still hold the
    /// focus, over the same text.
    pub(super) fn still_asks(&self, origin: Origin) -> bool {
        self.picker.open.is_none()
            && !self.sidebar_has_focus()
            && self.windows.focused_window() == origin.window
            && self.windows.buffer(origin.window) == Some(origin.buffer)
            && self.answers_current_buffer(origin, origin.revision)
    }

    /// Publishes one diagnostic set behind the buffer-version gate.
    ///
    /// Diagnostics are decoration. They change no buffer text, no line mapping,
    /// and no cursor position, and an obsolete set changes nothing at all. The
    /// set replaces the previous set of its own server alone, so a second
    /// server of the same language keeps the diagnostics that it reported.
    fn publish_diagnostics(&mut self, server: LanguageServerId, set: DiagnosticSet) -> Redraw {
        let Some(buffer) = self.buffers.find_path(set.path()) else {
            // The server may describe a file that no buffer holds.
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the path lookup returns a loaded buffer");
            return Redraw::Skipped;
        };
        if !set.is_current(file.text().revision()) {
            return Redraw::Skipped;
        }
        self.language.publish(buffer, server, set);
        Redraw::Needed
    }

    /// Moves the cursor to one definition target, in this buffer or another.
    ///
    /// The merge takes the first non-empty answer in declaration order, so a
    /// second server of the same language answers only while the first one
    /// finds nothing. See `docs/language-services.md`.
    fn follow_definition(&mut self, pending: &PendingQuery) -> Redraw {
        let Some((server, location)) = pending.definition() else {
            if self.still_loads(pending) {
                return self.report_loading();
            }
            self.set_message("no definition found", MessageLevel::Warning);
            return Redraw::Needed;
        };
        // The answer names a target, so the cursor leaves the call site. The
        // record runs before both branches move it, so one backward step
        // returns to that call site in this file and in another file alike.
        self.record_jump();
        if self.active_buffer().path() == Some(location.path.as_path()) {
            return self.move_to_position(location.span.start);
        }
        self.open_at(
            location.path.clone(),
            PendingPosition::Definition {
                position: location.span.start,
                origin: pending.origin.buffer,
                server,
            },
        )
    }

    /// Opens one path in the focused window and places the cursor at one
    /// position.
    ///
    /// A definition jump, an accepted picker row, and a step of the jump list
    /// all need this step, so all of them use one path. A buffer that the editor
    /// already holds moves the cursor at once. Every other path needs one file
    /// read, and the recorded jump waits for the completed load.
    pub(super) fn open_at(&mut self, path: PathBuf, position: PendingPosition) -> Redraw {
        match self.requested_path(&path) {
            Ok(path) => self.open_now(path, Some(position)),
            Err(redraw) => redraw,
        }
    }

    /// Shows the merged hover answer as a float.
    ///
    /// The merge joins the non-empty answers in declaration order, and one
    /// blank row separates the answers of two servers. The float joins the
    /// document of each markdown answer, and one answer of plain text keeps
    /// the whole join as text. See `docs/language-services.md`.
    fn show_hover(&mut self, pending: &PendingQuery) -> Redraw {
        let answers = pending.hover();
        if answers.is_empty() {
            if self.still_loads(pending) {
                return self.report_loading();
            }
            self.set_message("no hover information", MessageLevel::Info);
            return Redraw::Needed;
        }
        self.float = Some(Float::hover(HOVER_TITLE, &answers));
        Redraw::Needed
    }

    /// Applies the accepted formatter edits as one undoable transaction.
    ///
    /// An obsolete answer, a malformed range, and a buffer that already matches
    /// the formatter all leave the buffer as it is. The save follows either way.
    fn apply_format_edits(&mut self, buffer: BufferId, edits: &FormatEdits) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let cursor = self.view_of(buffer).cursor().position(file.text());
        let transaction = match edits.transaction(file.text(), cursor) {
            Ok(Some(transaction)) => transaction,
            // The buffer already matches the formatter.
            Ok(None) => return Redraw::Skipped,
            Err(error) => {
                self.set_message(
                    format!("the formatting answer was discarded: {error}"),
                    MessageLevel::Warning,
                );
                return Redraw::Needed;
            }
        };
        self.commit_to_buffer(buffer, transaction)
    }

    /// Applies one formatted document as one undoable transaction.
    ///
    /// An obsolete answer leaves the buffer as it is, because the user typed
    /// while the formatter ran and the save writes what the user typed.
    pub(super) fn commit_format(
        &mut self,
        buffer: BufferId,
        document: &FormattedDocument,
    ) -> Redraw {
        if self.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let cursor = self.view_of(buffer).cursor().position(file.text());
        let transaction = match document.transaction(file.text(), cursor) {
            Ok(transaction) => transaction,
            // The user typed while the formatter ran, so its answer describes
            // content that the buffer no longer holds.
            Err(FormatterFailure::Obsolete) => return Redraw::Skipped,
            Err(FormatterFailure::NotInstalled | FormatterFailure::Failed(_)) => {
                debug_assert!(
                    false,
                    "a transaction of one document fails only for an obsolete buffer version"
                );
                return Redraw::Skipped;
            }
        };
        self.commit_to_buffer(buffer, transaction)
    }

    /// Returns the view of a window that shows one buffer.
    ///
    /// The focused window comes first. A hidden buffer has no window, so it
    /// answers the view of the start of its text.
    pub(super) fn view_of(&self, buffer: BufferId) -> WindowState {
        std::iter::once(self.windows.focused_window())
            .chain(self.windows.window_ids())
            .find(|window| self.windows.buffer(*window) == Some(buffer))
            .and_then(|window| self.windows.state(window))
            .unwrap_or_else(|| WindowState::new(Viewport::new(NonZeroU16::MIN, NonZeroU16::MIN)))
    }

    /// Commits one transaction to a buffer that need not be active.
    fn commit_to_buffer(&mut self, buffer: BufferId, transaction: EditTransaction) -> Redraw {
        let change = |editing: &mut EditingState,
                      context: &mut EditContext<'_>,
                      window: &mut WindowState| {
            editing.apply_transaction(context, window, transaction)
        };
        let outcome = if buffer == self.active() {
            let outcome = self.edit(change);
            self.sync_context();
            outcome
        } else {
            // No window made this change, so each one follows its lines.
            let mut state = self.view_of(buffer);
            self.edit_buffer(buffer, None, &mut EditingState::new(), &mut state, change)
        };
        self.report(outcome)
    }

    /// Reports whether one answer still describes the current buffer version.
    pub(super) fn answers_current_buffer(&self, origin: Origin, revision: BufferRevision) -> bool {
        if origin.revision != revision {
            return false;
        }
        self.buffers
            .get(origin.buffer)
            .is_some_and(|file| file.text().revision() == revision)
    }

    /// Moves the cursor to the next or the previous diagnostic of the buffer.
    ///
    /// The diagnostics ascend by position, so the jump is deterministic. It
    /// wraps at both ends, and an empty set moves no cursor.
    pub(super) fn jump_diagnostic(&mut self, jump: DiagnosticJump) -> Redraw {
        let Some(cursor) = self.cursor_position() else {
            return Redraw::Skipped;
        };
        let target = self.language.findings(self.active()).jump(cursor, jump);
        let Some(target) = target else {
            self.set_message(NO_DIAGNOSTIC_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        };
        self.move_to_position(target)
    }

    /// Shows the diagnostics at the cursor position as a float.
    pub(super) fn show_diagnostic_float(&mut self) -> Redraw {
        let Some(cursor) = self.cursor_position() else {
            return Redraw::Skipped;
        };
        let found = self.language.findings(self.active()).at(cursor);
        if found.is_empty() {
            self.set_message(NO_DIAGNOSTIC_AT_CURSOR_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        }
        // The float names the producer of each diagnostic only while this
        // buffer carries more than one producer name. The state reads the
        // complete buffer, so a name never appears or disappears as the cursor
        // moves between two positions.
        let naming = self.language.findings(self.active()).naming();
        self.float = Some(Float::diagnostics(DIAGNOSTIC_TITLE, &found, naming));
        Redraw::Needed
    }

    /// Returns the protocol position of the cursor in the active buffer.
    fn cursor_position(&self) -> Option<DocumentPosition> {
        let text = self.buffers.get(self.active())?.text();
        Some(document_position(text, self.cursor().position(text)))
    }

    /// Returns the format-on-save state of one buffer.
    pub(super) fn format_on_save(&self, buffer: BufferId) -> FormatOnSave {
        let default = FormatOnSave::from_setting(self.settings.files.format_on_save);
        self.language.format_on_save(buffer, default)
    }

    /// Toggles format-on-save for the active buffer and reports the new state.
    ///
    /// The toggle is per buffer, so it changes no other buffer and no default.
    /// A buffer that no formatter can format keeps its state and reports the
    /// missing formatter, because a toggle there would change nothing that a
    /// save can perform.
    pub(super) fn toggle_format_on_save(&mut self) -> Redraw {
        let buffer = self.active();
        if self.buffer_formatter(buffer).is_none() {
            self.set_message(NO_FORMATTER_NOTE, MessageLevel::Info);
            return Redraw::Needed;
        }
        let next = self.format_on_save(buffer).toggled();
        self.language.set_format_on_save(buffer, next);
        self.set_message(next.message(), MessageLevel::Info);
        Redraw::Needed
    }

    /// Closes the open float and reports whether one was open.
    pub(super) fn close_float(&mut self) -> Redraw {
        if self.float.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }
}

/// The message that a diagnostic jump without any diagnostic shows.
pub(super) const NO_DIAGNOSTIC_NOTE: &str = "the buffer holds no diagnostic";

/// The message that the diagnostic float shows while the cursor marks none.
pub(super) const NO_DIAGNOSTIC_AT_CURSOR_NOTE: &str = "no diagnostic at the cursor";

/// The message that a server position outside the buffer shows.
pub(super) const OUTSIDE_BUFFER_NOTE: &str =
    "the language server named a position outside the buffer";

/// The title band of the hover float.
pub(super) const HOVER_TITLE: &str = " Hover ";

/// The title band of the diagnostic float.
pub(super) const DIAGNOSTIC_TITLE: &str = " Diagnostics ";

#[cfg(test)]
#[path = "language_ops_tests.rs"]
mod tests;
