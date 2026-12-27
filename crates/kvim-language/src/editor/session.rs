//! The persistent language-server session.
//! Adapted from ReviewGraph (MIT), src/analysis/lsp.rs.
//!
//! One session owns one server process for one language. It runs as one
//! background task, so the terminal event loop never reads, writes, or waits
//! for the server. The editor sends bounded requests through one queue and
//! receives typed results through another queue.
//!
//! The session speaks the Language Server Protocol only. The adapter supplies
//! the program, the arguments, the language identifier, and the initialization
//! options as data, so no code in this file names one server product.
//!
//! `kvim-lsp` owns the neutral half of that work: the child process, the
//! bounded transport, the standard-error recorder, the handshake, the shutdown
//! sequence, and the bounded restart of a failed attempt. This file owns the
//! editor half: the open documents, the buffer versions, the pending requests,
//! the diagnostic pulls, and the hover markup. It also translates every neutral
//! [`ProjectEvent`] of the supervisor into one editor [`LanguageOutcome`].
//!
//! Every request and published result carries the complete buffer revision that
//! produced its input. A result for an obsolete revision is rejected before
//! publication and never applied.
//!
//! A definition, a hover, and a diagnostic pull have no deadline. The editor
//! withdraws a request, and a newer request of the same kind replaces it. A
//! newer pull replaces the pull of its document. Each request that ends this way
//! receives `$/cancelRequest`, and its later answer is dropped. The session
//! therefore waits for at most one request of each kind and one pull for each
//! open document. See `docs/language-services.md`.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::num::NonZeroU8;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

use kvim_core::BufferRevision;
use kvim_lsp::{
    ArrayBudget, Attempt, AttemptEnd, ContentChange, Diagnostic, DiagnosticsModel, DocumentMapping,
    DocumentPosition, Envelopes, Handshake, LSP_CONTENT_MODIFIED, LSP_OPEN_DOCUMENTS_MAX,
    LSP_RESULT_ID_BYTES_MAX, LSP_SERVER_CANCELLED, LspBound, LspError, PositionEncoding,
    ProjectEvent, ProjectEvents, ProjectId, ProtocolSpan, ProtocolWriter, RawDiagnostic,
    RawTextEdit, RpcEnvelope, RpcId, SERVER_STATUS_METHOD, SaveNotification, ServerConversation,
    ServerEvent, ServerId, ServerInput, ServerReport, ServerSupervisor, SessionGeneration,
    SourceLocation, SynchronizationMode, TextEdit, TransportFactory, WorkspaceRoot,
    deserialize_bounded_array, enforce, file_uri_path, server_is_ready,
};
use kvim_settings::IndentSettings;
use kvim_syntax::SyntaxHighlighter;

use super::LanguageRegistry;
use super::document::{DiagnosticSet, FormatEdits, MarkupKind, MarkupText, ReportState};
use super::markup::MarkupDocument;
use super::progress::{ProgressReport, parse as parse_progress};
use crate::server::{LanguageServerId, ServerFormatting};

/// The editor requests that one session queue holds.
pub const LSP_REQUEST_QUEUE_CAPACITY: usize = 64;

/// The content changes of one document synchronization.
pub const LSP_CONTENT_CHANGES_MAX: usize = 4_096;

/// The edits of one formatting answer.
pub const LSP_FORMAT_EDITS_MAX: usize = 4_096;

/// The sections that one workspace configuration request may ask for.
///
/// The value matches [`LSP_OPEN_DOCUMENTS_MAX`], so a server may ask for every
/// open document at once and no more.
pub const LSP_CONFIGURATION_ITEMS_MAX: usize = LSP_OPEN_DOCUMENTS_MAX;

/// The deadline of one document formatting request.
pub const LSP_FORMAT_DEADLINE: Duration = Duration::from_secs(10);

/// The delay after which a change settles and the session pulls again.
///
/// The value is `debounce_text_changes` of Neovim 0.12, so one burst of edits
/// starts one pull. See `docs/language-services.md`.
pub const LSP_DIAGNOSTIC_PULL_DELAY: Duration = Duration::from_millis(150);

/// The notification that publishes the diagnostics of one document.
const DIAGNOSTICS_METHOD: &str = "textDocument/publishDiagnostics";

/// The notification that reports the state of one long server operation.
const PROGRESS_METHOD: &str = "$/progress";

/// The server request that creates one work-done progress token.
const PROGRESS_CREATE_METHOD: &str = "window/workDoneProgress/create";

/// The request that asks one server for the diagnostics of one document.
const DIAGNOSTIC_PULL_METHOD: &str = "textDocument/diagnostic";

/// The server request that asks the client to pull the diagnostics again.
const DIAGNOSTIC_REFRESH_METHOD: &str = "workspace/diagnostic/refresh";

/// The server request that asks the client for its workspace configuration.
const CONFIGURATION_METHOD: &str = "workspace/configuration";

/// The identity of one language-server request.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LanguageRequestId(u64);

impl LanguageRequestId {
    /// Returns the underlying value for logs and comparisons.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Which targets one definition answer offers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DefinitionTargets {
    /// Targets inside the workspace root alone.
    #[default]
    Workspace,
    /// Every file target, also outside the root, such as the source of a
    /// dependency.
    AnyFile,
}

/// Whether one language server can answer its questions.
///
/// A server that reports its status answers with empty values while it loads,
/// so a caller reads an empty answer of a loading server as unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerLoad {
    /// The server still loads its workspace.
    Loading,
    /// The server can answer.
    Ready,
}

/// One typed result of one language-server session.
#[derive(Debug)]
pub enum LanguageOutcome {
    /// The server published diagnostics for one document version.
    Diagnostics(DiagnosticSet),
    /// The server reported the state of one long operation.
    ///
    /// The report is decoration: it changes no buffer text and no cursor. It
    /// carries the generation of the attempt that produced it, so a report of a
    /// session that already restarted never changes visible state.
    Progress(ProgressReport),
    /// The server answered one definition request.
    Definition {
        /// The request that this answer completes.
        request: LanguageRequestId,
        /// The buffer revision that produced the answer.
        revision: BufferRevision,
        /// The offered targets, in answer order. See [`DefinitionTargets`].
        locations: Vec<SourceLocation>,
    },
    /// The server answered one hover request.
    Hover {
        /// The request that this answer completes.
        request: LanguageRequestId,
        /// The buffer revision that produced the answer.
        revision: BufferRevision,
        /// The text and its markup, or `None` when the server has nothing to
        /// say.
        markup: Option<MarkupText>,
    },
    /// The server answered one formatting request.
    Formatting {
        /// The request that this answer completes.
        request: LanguageRequestId,
        /// The accepted edits of one buffer version.
        edits: FormatEdits,
    },
    /// One request produced no value.
    Failed {
        /// The request that failed, or `None` for a session failure.
        request: Option<LanguageRequestId>,
        /// The typed reason.
        error: LspError,
    },
    /// One message of the editor or of the server could not be used.
    ///
    /// No request waits for it, the session keeps serving, and every pending
    /// request still receives its own outcome.
    Refused {
        /// The typed reason.
        error: LspError,
    },
    /// One diagnostic pull of the session failed or got no answer.
    ///
    /// No user action asked for it, and the previous set stays. A caller
    /// records it and shows nothing.
    PullFailed {
        /// The document of the pull, whose server now owes its report.
        path: PathBuf,
        /// The typed reason.
        error: LspError,
    },
    /// The server reported whether it still loads.
    Load(ServerLoad),
    /// The declared server is not installed, so this language has no service.
    ///
    /// The state is normal. The editor stays fully usable, and the session
    /// reports the state once.
    Unavailable,
    /// The session restarted after a server failure.
    ///
    /// The new server holds no document. The caller must open its buffers
    /// again.
    Restarted,
    /// The session stopped and accepts no further request.
    Stopped,
    /// The session recorded one fact about the server process.
    ///
    /// The editor writes the fact to its log and changes no visible state. See
    /// `docs/language-services.md`.
    Reported(ServerReport),
}

/// One typed result and the server whose session produced it.
#[derive(Debug)]
pub struct LanguageEvent {
    /// The server that owns the session.
    ///
    /// One language can run several servers, so every caller that records a
    /// state, or that merges an answer, reads this identity and never the
    /// adapter identifier alone.
    pub server: LanguageServerId,
    /// The typed result.
    pub outcome: LanguageOutcome,
}

/// The query that one request asks of the server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Query {
    /// Resolve the definition at one position.
    Definition(DocumentPosition),
    /// Describe the symbol at one position.
    Hover(DocumentPosition),
    /// Format the complete document.
    Format,
    /// Pull the diagnostics of the complete document.
    ///
    /// The session asks this query on its own, so no editor request waits for
    /// the answer. See `docs/language-services.md`.
    Diagnostics,
}

impl Query {
    /// Returns the protocol method of this query.
    const fn method(self) -> &'static str {
        match self {
            Self::Definition(_) => "textDocument/definition",
            Self::Hover(_) => "textDocument/hover",
            Self::Format => "textDocument/formatting",
            Self::Diagnostics => DIAGNOSTIC_PULL_METHOD,
        }
    }

    /// Returns the deadline of this query, when it has one.
    ///
    /// Only a format has a deadline. Every other query runs until the server
    /// answers it or the session withdraws it.
    const fn deadline(self) -> Option<Duration> {
        match self {
            Self::Format => Some(LSP_FORMAT_DEADLINE),
            Self::Definition(_) | Self::Hover(_) | Self::Diagnostics => None,
        }
    }
}

/// One message from the editor to one session.
#[derive(Debug)]
enum SessionRequest {
    /// Open one document with its exact content.
    Open {
        path: PathBuf,
        revision: BufferRevision,
        text: Arc<str>,
    },
    /// Synchronize one applied edit transaction.
    Change {
        path: PathBuf,
        revision: BufferRevision,
        changes: Vec<ContentChange>,
    },
    /// Close one document.
    Close { path: PathBuf },
    /// Report that the file of one document now holds its saved text.
    Save { path: PathBuf, text: Arc<str> },
    /// Ask one question about one document version.
    Query {
        id: LanguageRequestId,
        path: PathBuf,
        revision: BufferRevision,
        query: Query,
    },
}

/// The editor side of one session.
///
/// Every method returns without waiting, so the terminal event loop never
/// blocks on the server. A full queue returns [`LspError::Saturated`], and the
/// caller keeps its previous visible state.
#[derive(Debug)]
pub struct LanguageServerHandle {
    id: LanguageServerId,
    formatting: ServerFormatting,
    requests: mpsc::Sender<SessionRequest>,
    /// The newest request that the editor withdrew. A value of this kind holds
    /// no queue, so a full request queue loses no withdrawal.
    withdrawn: watch::Sender<u64>,
    next_id: AtomicU64,
    cancellation: CancellationToken,
}

impl LanguageServerHandle {
    /// Returns the server that owns the session.
    #[must_use]
    pub const fn id(&self) -> LanguageServerId {
        self.id
    }

    /// Reports whether this server formats the documents of its language.
    ///
    /// Exactly one declared server of one adapter formats, so a caller sends
    /// every formatting request to the one handle that answers
    /// [`ServerFormatting::Enabled`].
    #[must_use]
    pub const fn formatting(&self) -> ServerFormatting {
        self.formatting
    }

    /// Opens one document with the exact text of one buffer version.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::Saturated`] when the queue is full and
    /// [`LspError::Stopped`] after the session stopped.
    pub fn open(
        &self,
        path: &Path,
        revision: impl Into<BufferRevision>,
        text: Arc<str>,
    ) -> Result<(), LspError> {
        let revision = revision.into();
        self.send(SessionRequest::Open {
            path: path.to_path_buf(),
            revision,
            text,
        })
    }

    /// Synchronizes one applied edit transaction.
    ///
    /// Build the changes with [`content_changes`] from the buffer as it was
    /// before the transaction, and pass the version that the transaction
    /// produced.
    ///
    /// [`content_changes`]: super::content_changes
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn change(
        &self,
        path: &Path,
        revision: impl Into<BufferRevision>,
        changes: Vec<ContentChange>,
    ) -> Result<(), LspError> {
        let revision = revision.into();
        self.send(SessionRequest::Change {
            path: path.to_path_buf(),
            revision,
            changes,
        })
    }

    /// Closes one document.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn close(&self, path: &Path) -> Result<(), LspError> {
        self.send(SessionRequest::Close {
            path: path.to_path_buf(),
        })
    }

    /// Reports that the file of one document was written.
    ///
    /// `text` is the saved text. The session sends `textDocument/didSave` only
    /// to a server that asks for it, and the text only when the server asks
    /// for the text. A document that the session does not hold is ignored.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn save(&self, path: &Path, text: Arc<str>) -> Result<(), LspError> {
        self.send(SessionRequest::Save {
            path: path.to_path_buf(),
            text,
        })
    }

    /// Asks for the definition at one position of one buffer version.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn definition(
        &self,
        path: &Path,
        revision: impl Into<BufferRevision>,
        position: DocumentPosition,
    ) -> Result<LanguageRequestId, LspError> {
        self.query(path, revision.into(), Query::Definition(position))
    }

    /// Asks for the hover text at one position of one buffer version.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn hover(
        &self,
        path: &Path,
        revision: impl Into<BufferRevision>,
        position: DocumentPosition,
    ) -> Result<LanguageRequestId, LspError> {
        self.query(path, revision.into(), Query::Hover(position))
    }

    /// Asks for the formatting edits of one buffer version.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`LanguageServerHandle::open`].
    pub fn format(
        &self,
        path: &Path,
        revision: impl Into<BufferRevision>,
    ) -> Result<LanguageRequestId, LspError> {
        self.query(path, revision.into(), Query::Format)
    }

    /// Withdraws one request and every earlier request of this handle.
    ///
    /// Each one that still waits ends with [`LspError::Cancelled`], and the
    /// server receives `$/cancelRequest` for it. A later answer is dropped. A
    /// request that already ended does not change.
    pub fn withdraw(&self, request: LanguageRequestId) {
        self.withdrawn
            .send_modify(|through| *through = (*through).max(request.get()));
    }

    /// Cancels the session and every request that it holds.
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    fn query(
        &self,
        path: &Path,
        revision: BufferRevision,
        query: Query,
    ) -> Result<LanguageRequestId, LspError> {
        let id = LanguageRequestId(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        self.send(SessionRequest::Query {
            id,
            path: path.to_path_buf(),
            revision,
            query,
        })?;
        Ok(id)
    }

    fn send(&self, request: SessionRequest) -> Result<(), LspError> {
        self.requests
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => LspError::Saturated,
                mpsc::error::TrySendError::Closed(_) => LspError::Stopped,
            })
    }
}

/// The indent that one formatting request sends.
///
/// The width is resolved before the session starts. One session serves one
/// language, and only the adapter of that language declares its width, so
/// `LanguageServices` reads the adapter once and hands the resolved width to
/// the session. `EditorSettings` owns the resolution order, and the session
/// holds no unresolved indent value. See `docs/settings.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FormatIndent {
    /// The number of cells that one indent level takes.
    pub(super) columns: NonZeroU8,
    /// Insert spaces instead of one tab character.
    pub(super) expand_tab: bool,
}

impl FormatIndent {
    /// Resolves the formatting indent of one language.
    ///
    /// `language` is the width that the adapter of the session declares, or
    /// `None` for a session that no adapter serves.
    pub(super) fn for_language(settings: &IndentSettings, language: Option<NonZeroU8>) -> Self {
        Self {
            columns: settings.indent_columns(language),
            expand_tab: settings.expand_tab,
        }
    }
}

/// The stable data of one session, which every restart reuses.
pub(super) struct SessionConfig {
    /// Which definition targets the session offers.
    pub(super) definition_targets: DefinitionTargets,
    /// The server that owns the session.
    pub(super) id: LanguageServerId,
    /// The neutral address of this session inside its project.
    ///
    /// Every neutral record of `kvim-lsp` carries this pair, so the adapter of
    /// this file translates one project's records and never mixes two projects.
    pub(super) project: ProjectId,
    /// The neutral identity of this server inside that project.
    pub(super) server_id: ServerId,
    /// The protocol language identifier of every document of this session.
    pub(super) language_id: &'static str,
    /// The program that runs the server, which titles one overlay group.
    pub(super) server: &'static str,
    /// Whether this server formats the documents of its language.
    pub(super) formatting: ServerFormatting,
    /// The containment boundary of every path and every `file` URI.
    pub(super) root: WorkspaceRoot,
    /// The initialization options that the adapter declared.
    pub(super) options: Value,
    /// The workspace settings that the adapter declared, or `None`.
    ///
    /// A declaration that names settings opens the configuration channel of its
    /// session: the handshake declares the client capability, the session sends
    /// one notification, and it answers the request of the server. See
    /// `docs/language-services.md`.
    pub(super) workspace_settings: Option<Value>,
    /// The resolved indent that one formatting request sends.
    pub(super) indent: FormatIndent,
    /// Whether the session parses and publishes diagnostics.
    pub(super) diagnostics_enabled: bool,
    /// The adapters that name the code of one fence of a hover answer.
    ///
    /// The session runs off the terminal event loop, so it performs the
    /// Tree-sitter highlight that the loop must never run. See
    /// `docs/language-services.md`.
    pub(super) registry: LanguageRegistry,
}

/// One document that the session holds open.
struct OpenDocument {
    /// The `file` URI of the document.
    uri: String,
    /// The buffer revision of the content that the server holds.
    buffer_revision: BufferRevision,
    /// The protocol document version of that content.
    revision: i64,
    /// The position conversion of this document.
    ///
    /// A UTF-16 session mirrors the exact text that the server holds, because a
    /// UTF-16 column only means something against the line that it indexes. A
    /// UTF-8 session mirrors no text. See `docs/language-services.md`.
    mapping: DocumentMapping,
    /// The result identifier of the last pulled report of this document.
    ///
    /// The next pull repeats it, so the server may answer that the previous set
    /// is unchanged instead of sending it again.
    result_id: Option<String>,
    /// The moment at which the next pull of this document is due.
    ///
    /// `None` names a document that needs no pull. A push session never sets
    /// the field.
    pull_due: Option<Instant>,
    /// The last published set of a pull session, which a pull never replaces.
    ///
    /// A pull server publishes the findings of its compiler check on its own.
    pushed: Vec<Diagnostic>,
    /// The last pulled set of a pull session, which a publication never
    /// replaces.
    pulled: Vec<Diagnostic>,
    /// The buffer revision of the newest pulled report, or `None` before the
    /// first one and after a failed pull.
    reported: Option<BufferRevision>,
}

impl OpenDocument {
    /// Reports whether one pull of this document is due at one moment.
    fn is_pull_due(&self, now: Instant) -> bool {
        self.pull_due.is_some_and(|due| due <= now)
    }

    /// Returns what a session that asks for reports states about this
    /// document.
    fn report_state(&self) -> ReportState {
        self.reported
            .map_or(ReportState::Owed, ReportState::Covered)
    }

    /// Returns the published and the pulled findings of a pull session.
    fn both_sets(&self) -> Vec<Diagnostic> {
        self.pushed.iter().chain(&self.pulled).cloned().collect()
    }
}

/// One request that waits for an answer.
struct PendingRequest {
    /// The editor identity of the request, or `None` when the session asked.
    ///
    /// The session pulls the diagnostics on its own, so no editor request waits
    /// for that answer. See `docs/language-services.md`.
    id: Option<LanguageRequestId>,
    /// The document of the request.
    path: PathBuf,
    /// The buffer revision that the request asked about.
    buffer_revision: BufferRevision,
    /// The question that the request asked.
    query: Query,
    /// The moment after which the request is a timeout, when it has one.
    deadline: Option<Instant>,
}

/// Starts one session and returns its editor handle.
///
/// The session runs as one background task. The task owns the child process,
/// the framing, and every timer, so the terminal event loop stays free.
pub(super) fn start(
    factory: TransportFactory,
    config: SessionConfig,
    events: mpsc::Sender<LanguageEvent>,
    cancellation: CancellationToken,
) -> (LanguageServerHandle, tokio::task::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel(LSP_REQUEST_QUEUE_CAPACITY);
    let (withdraw, withdrawn) = watch::channel(0);
    let handle = LanguageServerHandle {
        id: config.id,
        formatting: config.formatting,
        requests: sender,
        withdrawn: withdraw,
        next_id: AtomicU64::new(0),
        cancellation: cancellation.clone(),
    };
    let task = tokio::spawn(supervise(
        factory,
        config,
        receiver,
        withdrawn,
        events,
        cancellation,
    ));
    (handle, task)
}

/// Runs the bounded restart loop of `kvim-lsp` over one editor session.
///
/// `kvim-lsp` owns the process, the handshake, the shutdown, and the restart
/// bounds. This function supplies the editor conversation and the translation of
/// every neutral record.
async fn supervise(
    factory: TransportFactory,
    config: SessionConfig,
    mut requests: mpsc::Receiver<SessionRequest>,
    withdrawn: watch::Receiver<u64>,
    events: mpsc::Sender<LanguageEvent>,
    cancellation: CancellationToken,
) {
    let server = config.id;
    let reports = events.clone();
    let supervisor = ServerSupervisor {
        address: config.project.server(config.server_id),
        factory,
        handshake: Handshake {
            root: &config.root,
            options: &config.options,
            settings: config.workspace_settings.as_ref(),
        },
        conversation: LanguageConversation {
            config: &config,
            events: &events,
            requests: &mut requests,
            withdrawn,
        },
        events: LanguageEvents {
            server,
            events: events.clone(),
            cancellation: cancellation.clone(),
        },
        report: move |report| {
            // A full result queue drops the report. The capture is a report,
            // never a failure path, and a wait here would stop the drain and
            // fill the pipe of the child.
            let _ = reports.try_send(LanguageEvent {
                server,
                outcome: LanguageOutcome::Reported(report),
            });
        },
    };
    supervisor.run(&cancellation).await;
    // No attempt follows, so every question that still waits in the queue ends
    // here.
    requests.close();
    while let Ok(request) = requests.try_recv() {
        if let SessionRequest::Query { id, .. } = request {
            end_stopped(&events, server, id, &cancellation).await;
        }
    }
}

/// Delivers one result, and gives it up when the session is cancelled while
/// the result queue is full.
///
/// A cancelled session has no reader that must receive the result, and a wait
/// for room would hold the shutdown.
async fn deliver(
    events: &mpsc::Sender<LanguageEvent>,
    server: LanguageServerId,
    outcome: LanguageOutcome,
    cancellation: &CancellationToken,
) -> Result<(), LspError> {
    tokio::select! {
        biased;
        sent = events.send(LanguageEvent { server, outcome }) => {
            sent.map_err(|_| LspError::Stopped)
        }
        () = cancellation.cancelled() => Ok(()),
    }
}

/// Ends one request of a session that serves it no longer.
async fn end_stopped(
    events: &mpsc::Sender<LanguageEvent>,
    server: LanguageServerId,
    request: LanguageRequestId,
    cancellation: &CancellationToken,
) {
    let outcome = LanguageOutcome::Failed {
        request: Some(request),
        error: LspError::Stopped,
    };
    // A closed queue has no editor that waits for the request.
    let _ = deliver(events, server, outcome, cancellation).await;
}

/// Translates every neutral record of one supervised server.
///
/// The record vocabulary of `kvim-lsp` names no editor state. This adapter is
/// the one place that turns it into the outcome vocabulary of the editor.
struct LanguageEvents {
    /// The server that owns the session.
    server: LanguageServerId,
    /// The result queue of the language service.
    events: mpsc::Sender<LanguageEvent>,
    /// The token that ends the session, also while the result queue is full.
    cancellation: CancellationToken,
}

impl ProjectEvents for LanguageEvents {
    async fn record(&mut self, event: ProjectEvent) {
        let outcome = match event.event {
            ServerEvent::Started => LanguageOutcome::Reported(ServerReport::Started),
            ServerEvent::Reported(report) => LanguageOutcome::Reported(report),
            ServerEvent::Unavailable => LanguageOutcome::Unavailable,
            ServerEvent::Failed(error) => LanguageOutcome::Failed {
                request: None,
                error,
            },
            // The new server holds no document, so the caller must open its
            // buffers again before it queries them.
            ServerEvent::Restarted { .. } => LanguageOutcome::Restarted,
            ServerEvent::Stopped => LanguageOutcome::Stopped,
        };
        let _ = deliver(&self.events, self.server, outcome, &self.cancellation).await;
    }
}

/// The editor conversation that serves every attempt of one session.
///
/// The value survives a restart, because the request queue of the editor belongs
/// to the session and not to one server process. Every other piece of live state
/// belongs to [`Session`], which one attempt builds and drops.
struct LanguageConversation<'a> {
    config: &'a SessionConfig,
    events: &'a mpsc::Sender<LanguageEvent>,
    requests: &'a mut mpsc::Receiver<SessionRequest>,
    withdrawn: watch::Receiver<u64>,
}

impl ServerConversation for LanguageConversation<'_> {
    async fn serve(&mut self, attempt: Attempt<'_>) -> AttemptEnd {
        // Every negotiated value belongs to one server attempt, so a restart
        // reads the capabilities of the new server again. See
        // `docs/language-services.md`.
        let mut session = Session {
            config: self.config,
            generation: attempt.generation,
            encoding: attempt.capabilities.encoding(),
            synchronization: attempt.capabilities.synchronization(),
            diagnostics: attempt.capabilities.diagnostics().clone(),
            events: self.events,
            cancellation: attempt.cancellation.clone(),
            writer: attempt.writer,
            documents: HashMap::new(),
            pending: HashMap::new(),
            withdrawn: self.withdrawn.clone(),
            highlighter: SyntaxHighlighter::new(),
            save: attempt.capabilities.save(),
            refused: HashSet::new(),
            load: None,
        };
        let end = session
            .serve(attempt.envelopes, self.requests, attempt.cancellation)
            .await;
        // The next attempt answers no question of this one.
        for request in session
            .pending
            .drain()
            .filter_map(|(_, pending)| pending.id)
        {
            end_stopped(self.events, self.config.id, request, attempt.cancellation).await;
        }
        end
    }
}

/// The live state of one server attempt.
struct Session<'a> {
    config: &'a SessionConfig,
    /// The attempt that this session serves, which every progress report names.
    generation: SessionGeneration,
    /// The position encoding that the handshake negotiated.
    ///
    /// The supervisor completes the handshake before it builds this value, so
    /// the encoding always names what the running server confirmed.
    encoding: PositionEncoding,
    /// The change notification that the handshake selected.
    ///
    /// The mode belongs to one server attempt, so a restart reads the
    /// capability again. See `docs/language-services.md`.
    synchronization: SynchronizationMode,
    /// The diagnostic model that the handshake selected.
    ///
    /// The model belongs to one server attempt, so a restart reads the
    /// capability again. See `docs/language-services.md`.
    diagnostics: DiagnosticsModel,
    events: &'a mpsc::Sender<LanguageEvent>,
    /// The token of the attempt, which ends a wait for the result queue.
    cancellation: CancellationToken,
    /// The writer of the attempt, which the supervisor keeps for the shutdown.
    writer: &'a mut ProtocolWriter<ServerInput>,
    documents: HashMap<PathBuf, OpenDocument>,
    /// The requests that wait for an answer: at most one of each query kind of
    /// the editor, and one pull for each open document.
    pending: HashMap<u64, PendingRequest>,
    /// The newest request that the editor withdrew.
    withdrawn: watch::Receiver<u64>,
    /// The highlighter that names the roles of the fences of a hover answer.
    ///
    /// The session owns it, so the compiled query of a language serves every
    /// later answer of that session and leaves with it.
    highlighter: SyntaxHighlighter,
    /// What a save notification carries, or `None` for a server that asks for
    /// none.
    save: Option<SaveNotification>,
    /// The documents whose text the server cannot take, so their later changes
    /// report nothing again.
    refused: HashSet<PathBuf>,
    /// The last load state that the server reported.
    load: Option<ServerLoad>,
}

impl Session<'_> {
    /// Serves the editor until the server or the caller ends the attempt.
    async fn serve(
        &mut self,
        envelopes: &mut Envelopes,
        requests: &mut mpsc::Receiver<SessionRequest>,
        cancellation: &CancellationToken,
    ) -> AttemptEnd {
        loop {
            let deadline = self.next_deadline();
            let step = tokio::select! {
                biased;
                () = cancellation.cancelled() => return AttemptEnd::Stopped,
                envelope = envelopes.recv() => match envelope {
                    Some(Ok(envelope)) => self.dispatch(envelope).await,
                    Some(Err(error)) => return AttemptEnd::Failed(error),
                    None => return AttemptEnd::Failed(LspError::Stopped),
                },
                // Before the next request, so the server learns of a
                // withdrawal before the request that replaces the old one.
                Ok(()) = self.withdrawn.changed() => self.end_withdrawn().await,
                request = requests.recv() => match request {
                    Some(request) => self.handle(request).await,
                    None => return AttemptEnd::Stopped,
                },
                () = sleep_until(deadline), if deadline.is_some() => self.expire().await,
            };
            if let Err(error) = step {
                return AttemptEnd::Failed(error);
            }
            // One step can open a document, apply a change, or complete a pull,
            // and each of those can make one pull due.
            if let Err(error) = self.fire_pulls().await {
                return AttemptEnd::Failed(error);
            }
        }
    }

    /// Routes one received message.
    async fn dispatch(&mut self, envelope: RpcEnvelope) -> Result<(), LspError> {
        if let Some(method) = envelope.method {
            if let Some(id) = envelope.id {
                // An unanswered server request stalls the server, so kvim always
                // answers. It accepts the creation of one progress token,
                // because the overlay shows the reports of that token. It asks
                // for every open document again after a refresh request, and it
                // answers the configuration request while its declaration names
                // settings. It reports every other method as unknown.
                return match method.as_str() {
                    PROGRESS_CREATE_METHOD => self.writer.accept_server_request(id).await,
                    DIAGNOSTIC_REFRESH_METHOD => {
                        self.writer.accept_server_request(id).await?;
                        self.schedule_every_pull();
                        Ok(())
                    }
                    CONFIGURATION_METHOD => {
                        self.answer_configuration(id, envelope.params.as_deref())
                            .await
                    }
                    _ => self.writer.reject_server_request(id).await,
                };
            }
            if method == SERVER_STATUS_METHOD {
                return self.status(envelope.params.as_deref()).await;
            }
            let result = self.notification(&method, envelope.params.as_deref());
            return self.report(None, result).await;
        }
        let Some(RpcId::Unsigned(id)) = envelope.id else {
            return Ok(());
        };
        let Some(pending) = self.pending.remove(&id) else {
            return Ok(());
        };
        if pending.id.is_none()
            && let Some(error) = &envelope.error
            && matches!(error.code, LSP_SERVER_CANCELLED | LSP_CONTENT_MODIFIED)
        {
            let wanted = error.code == LSP_CONTENT_MODIFIED || error.retriggers();
            self.cancelled_pull(&pending.path, wanted);
            return Ok(());
        }
        let result = match (envelope.error, envelope.result) {
            (Some(error), _) => Err(LspError::Response { code: error.code }),
            (None, Some(value)) => self.answer(&pending, &value),
            (None, None) => Err(LspError::MalformedResponse),
        };
        match pending.id {
            Some(request) => self.report(Some(request), result).await,
            None => self.report_pull(&pending.path, result).await,
        }
    }

    /// Answers the workspace configuration request of one server.
    ///
    /// One item that names a section receives that member of the declared
    /// settings. An item that names no section, or the empty section, receives
    /// the complete object. A section that the object does not hold receives the
    /// null value. A declaration that names no settings, and a malformed
    /// request, both report the method as unknown, so the server never stalls.
    /// See `docs/language-services.md`.
    async fn answer_configuration(
        &mut self,
        id: RpcId,
        params: Option<&RawValue>,
    ) -> Result<(), LspError> {
        let Some(settings) = self.config.workspace_settings.clone() else {
            return self.writer.reject_server_request(id).await;
        };
        let Ok(items) = configuration_items(params) else {
            return self.writer.reject_server_request(id).await;
        };
        let answer: Vec<Value> = items
            .iter()
            .map(|item| configuration_section(&settings, item.section.as_deref()))
            .collect();
        self.writer
            .answer_server_request(id, Value::Array(answer))
            .await
    }

    /// Records and publishes the load state of one server status.
    async fn status(&mut self, params: Option<&RawValue>) -> Result<(), LspError> {
        let load = match server_is_ready(params) {
            Some(true) => ServerLoad::Ready,
            Some(false) => ServerLoad::Loading,
            None => return Ok(()),
        };
        let previous = self.load.replace(load);
        match (previous, load) {
            (Some(ServerLoad::Loading), ServerLoad::Ready) => self.schedule_every_pull(),
            (_, ServerLoad::Loading) if previous != Some(load) => {}
            _ => return Ok(()),
        }
        self.publish(LanguageOutcome::Load(load)).await
    }

    /// Publishes the diagnostics and the progress of one notification.
    ///
    /// Every other notification carries no visible state, so the session
    /// ignores it.
    fn notification(
        &mut self,
        method: &str,
        params: Option<&RawValue>,
    ) -> Result<Option<LanguageOutcome>, LspError> {
        match method {
            PROGRESS_METHOD => Ok(parse_progress(params, self.generation, self.config.server)
                .map(LanguageOutcome::Progress)),
            DIAGNOSTICS_METHOD => self.diagnostics(params),
            _ => Ok(None),
        }
    }

    /// Publishes the diagnostics of one notification.
    fn diagnostics(
        &mut self,
        params: Option<&RawValue>,
    ) -> Result<Option<LanguageOutcome>, LspError> {
        if !self.config.diagnostics_enabled {
            return Ok(None);
        }
        let params = params.ok_or(LspError::MalformedResponse)?;
        let published: PublishedDiagnostics =
            serde_json::from_str(params.get()).map_err(|_| LspError::MalformedResponse)?;
        // A server may describe a file outside the root, such as the source of
        // a dependency. The editor opened no such document for it.
        let Ok(path) = self.config.root.path_from_uri(&published.uri) else {
            return Ok(None);
        };
        let pulls = self.pulls();
        let asks = self.asks_for_reports();
        let Some(document) = self.documents.get_mut(&path) else {
            // The server may describe a file that the editor never opened.
            return Ok(None);
        };
        // A notification for an earlier document revision is obsolete. It never
        // reaches visible state and never enters a cache.
        if published
            .version
            .is_some_and(|version| version != document.revision)
        {
            return Ok(None);
        }
        // One publication is one bounded message, which bounds the items.
        let raw: Vec<RawDiagnostic> = serde_json::from_str(published.diagnostics.get())
            .map_err(|_| LspError::MalformedResponse)?;
        // Every diagnostic records its producer, so a buffer that several
        // servers describe can name the server that found each problem. Every
        // range converts against the text that the server holds.
        let diagnostics = raw
            .into_iter()
            .map(|diagnostic| {
                diagnostic.into_diagnostic(self.config.id.server(), &document.mapping)
            })
            .collect::<Result<Vec<_>, LspError>>()?;
        let diagnostics = if pulls {
            document.pushed = diagnostics;
            document.both_sets()
        } else {
            diagnostics
        };
        let report = if asks {
            document.report_state()
        } else {
            ReportState::Unrequested
        };
        let set = DiagnosticSet::new(path, document.buffer_revision, diagnostics, report);
        Ok(Some(LanguageOutcome::Diagnostics(set)))
    }

    /// Applies one editor request.
    async fn handle(&mut self, request: SessionRequest) -> Result<(), LspError> {
        match request {
            SessionRequest::Open {
                path,
                revision,
                text,
            } => {
                self.refused.remove(&path);
                let result = self.open(path.clone(), revision, &text).await;
                self.synchronized(path, result).await
            }
            SessionRequest::Change {
                path,
                revision,
                changes,
            } => {
                if self.refused.contains(&path) {
                    return Ok(());
                }
                let result = self.change(&path, revision, &changes).await;
                self.synchronized(path, result).await
            }
            SessionRequest::Close { path } => {
                if self.refused.remove(&path) {
                    return Ok(());
                }
                let result = self.close(&path).await;
                self.report(None, result.map(|()| None)).await
            }
            SessionRequest::Save { path, text } => {
                let result = self.saved(&path, &text).await;
                self.report(None, result.map(|()| None)).await
            }
            SessionRequest::Query {
                id,
                path,
                revision,
                query,
            } => {
                let result = self.query(id, path, revision, query).await;
                self.report(Some(id), result.map(|()| None)).await
            }
        }
    }

    /// Reports the result of one open or change.
    ///
    /// A text above the message bound never reaches the server, so the server
    /// would answer about other text. The session therefore gives the document
    /// up until the next open, and it keeps serving every other document.
    async fn synchronized(
        &mut self,
        path: PathBuf,
        result: Result<(), LspError>,
    ) -> Result<(), LspError> {
        if matches!(
            result,
            Err(LspError::Bounds {
                measure: LspBound::OutgoingMessageBytes,
                ..
            })
        ) {
            if self.documents.contains_key(&path) {
                self.close(&path).await?;
            }
            self.refused.insert(path);
        }
        self.report(None, result.map(|()| None)).await
    }

    /// Sends the save notification that the server asked for.
    async fn saved(&mut self, path: &Path, text: &str) -> Result<(), LspError> {
        let (Some(save), Some(document)) = (self.save, self.documents.get(path)) else {
            return Ok(());
        };
        let mut params = json!({ "textDocument": { "uri": document.uri } });
        if save == SaveNotification::Text {
            params["text"] = Value::String(text.to_owned());
        }
        self.writer.notify("textDocument/didSave", params).await
    }

    async fn open(
        &mut self,
        path: PathBuf,
        revision: BufferRevision,
        text: &str,
    ) -> Result<(), LspError> {
        let uri = self.config.root.uri(&path)?;
        if self.documents.contains_key(&path) {
            // A second open replaces the server copy, so the old copy closes
            // first and the revision starts again.
            self.close(&path).await?;
        }
        enforce(
            self.documents.len().saturating_add(1),
            LSP_OPEN_DOCUMENTS_MAX,
            LspBound::OpenDocuments,
        )?;
        self.writer
            .notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.config.language_id,
                        "version": 1,
                        "text": text,
                    }
                }),
            )
            .await?;
        // A pull session asks for a new document at once, and a push session
        // waits for the notification of the server.
        let pull_due = self.pulls().then(Instant::now);
        self.documents.insert(
            path,
            OpenDocument {
                uri,
                buffer_revision: revision,
                revision: 1,
                mapping: DocumentMapping::new(
                    self.encoding,
                    self.synchronization.mirroring(),
                    text,
                ),
                result_id: None,
                pushed: Vec::new(),
                pulled: Vec::new(),
                reported: None,
                pull_due,
            },
        );
        Ok(())
    }

    async fn change(
        &mut self,
        path: &Path,
        buffer_revision: BufferRevision,
        changes: &[ContentChange],
    ) -> Result<(), LspError> {
        enforce(
            changes.len(),
            LSP_CONTENT_CHANGES_MAX,
            LspBound::ContentChanges,
        )?;
        let pulls = self.pulls();
        let document = self.documents.get(path).ok_or(LspError::DocumentNotOpen)?;
        let revision = document.revision.saturating_add(1);
        let content_changes = match self.synchronization {
            // The server accepts no change notification, so the session sends
            // none. Its copy keeps the text of the open, and the recorded
            // version keeps that text, so every later request of this document
            // reports a stale version instead of an answer that describes text
            // the server does not hold.
            SynchronizationMode::None => return Ok(()),
            // A full synchronization carries no range. The mirror holds the
            // text that the server still holds, so the projection of the
            // changes is the text that the server must hold next.
            SynchronizationMode::Full => {
                vec![json!({ "text": document.mapping.projected(changes)? })]
            }
            // Every change addresses the text that the server still holds, so
            // every range converts against the mirror before the mirror moves
            // on.
            SynchronizationMode::Incremental => {
                let mut content_changes = Vec::with_capacity(changes.len());
                for change in changes {
                    let range = document.mapping.span_to_protocol(change.span)?;
                    content_changes.push(json!({ "range": range, "text": change.text }));
                }
                content_changes
            }
        };
        let uri = document.uri.clone();
        self.writer
            .notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": revision },
                    "contentChanges": content_changes,
                }),
            )
            .await?;
        // The server copy changes only after the notification reached it, so a
        // failed write leaves the recorded version, revision, and mirror
        // untouched.
        let document = self
            .documents
            .get_mut(path)
            .ok_or(LspError::DocumentNotOpen)?;
        document.revision = revision;
        document.buffer_revision = buffer_revision;
        // The next pull waits until the change settles, so one burst of edits
        // starts one request.
        document.pull_due = pulls.then(|| Instant::now() + LSP_DIAGNOSTIC_PULL_DELAY);
        if let Err(error) = document.mapping.apply(changes) {
            // The mirror and the server copy now hold different text, so every
            // later conversion of this document would read the wrong line. The
            // session drops the document instead, and every later request of
            // that document reports that it is not open. A refused earlier
            // change reaches this branch, because the editor then sent a change
            // that describes text the server never received.
            self.documents.remove(path);
            return Err(error);
        }
        Ok(())
    }

    async fn close(&mut self, path: &Path) -> Result<(), LspError> {
        let document = self
            .documents
            .remove(path)
            .ok_or(LspError::DocumentNotOpen)?;
        // A pending answer for a closed document can never publish, so every
        // request of it ends now.
        self.end_requests(
            || LspError::StaleVersion,
            |pending| pending.path.as_path() == path,
        )
        .await?;
        self.writer
            .notify(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": document.uri } }),
            )
            .await
    }

    async fn query(
        &mut self,
        id: LanguageRequestId,
        path: PathBuf,
        revision: BufferRevision,
        query: Query,
    ) -> Result<(), LspError> {
        // The editor withdrew the request while it waited in the queue.
        if id.get() <= *self.withdrawn.borrow() {
            return Err(LspError::Cancelled);
        }
        let document = self.documents.get(&path).ok_or(LspError::DocumentNotOpen)?;
        // The request must describe the content that the server holds.
        if document.buffer_revision != revision {
            return Err(LspError::StaleVersion);
        }
        // A newer request replaces the older request of its kind.
        self.end_requests(
            || LspError::Cancelled,
            |pending| {
                pending.id.is_some()
                    && mem::discriminant(&pending.query) == mem::discriminant(&query)
            },
        )
        .await?;
        let document = self.documents.get(&path).ok_or(LspError::DocumentNotOpen)?;
        let params = self.query_params(document, query)?;
        let protocol_id = self.writer.request(query.method(), params).await?;
        self.pending.insert(
            protocol_id,
            PendingRequest {
                id: Some(id),
                path,
                buffer_revision: revision,
                query,
                deadline: query.deadline().map(|deadline| Instant::now() + deadline),
            },
        );
        Ok(())
    }

    /// Ends every request that the editor withdrew.
    async fn end_withdrawn(&mut self) -> Result<(), LspError> {
        let through = *self.withdrawn.borrow_and_update();
        self.end_requests(
            || LspError::Cancelled,
            |pending| pending.id.is_some_and(|id| id.get() <= through),
        )
        .await
    }

    /// Ends every waiting request that `ends` names.
    ///
    /// The server keeps working unless the client withdraws a request, so each
    /// one receives `$/cancelRequest`, and a later answer finds no request. A
    /// request of the editor ends with `error`. A pull has no caller to tell.
    async fn end_requests(
        &mut self,
        error: fn() -> LspError,
        ends: impl Fn(&PendingRequest) -> bool,
    ) -> Result<(), LspError> {
        let ended: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| ends(pending))
            .map(|(protocol_id, _)| *protocol_id)
            .collect();
        for protocol_id in ended {
            let Some(pending) = self.pending.remove(&protocol_id) else {
                continue;
            };
            self.writer
                .notify("$/cancelRequest", json!({ "id": protocol_id }))
                .await?;
            let Some(request) = pending.id else {
                continue;
            };
            self.publish(LanguageOutcome::Failed {
                request: Some(request),
                error: error(),
            })
            .await?;
        }
        Ok(())
    }

    /// Builds the parameters of one question in the negotiated encoding.
    fn query_params(&self, document: &OpenDocument, query: Query) -> Result<Value, LspError> {
        let uri = &document.uri;
        Ok(match query {
            Query::Definition(position) | Query::Hover(position) => json!({
                "textDocument": { "uri": uri },
                "position": document.mapping.to_protocol(position)?,
            }),
            Query::Format => json!({
                "textDocument": { "uri": uri },
                "options": {
                    "tabSize": u32::from(self.config.indent.columns.get()),
                    "insertSpaces": self.config.indent.expand_tab,
                },
            }),
            // The session builds a pull on its own, because that request also
            // carries the provider identifier and the previous result
            // identifier.
            Query::Diagnostics => json!({ "textDocument": { "uri": uri } }),
        })
    }

    /// Converts one answer while its buffer version is still current.
    fn convert(
        &mut self,
        pending: &PendingRequest,
        result: &RawValue,
    ) -> Result<LanguageOutcome, LspError> {
        // Only an editor query reaches this conversion, and every editor query
        // carries its identity.
        let request = pending.id.ok_or(LspError::MalformedResponse)?;
        let document = self
            .documents
            .get(&pending.path)
            .ok_or(LspError::DocumentNotOpen)?;
        // The buffer changed after the request, so the answer describes text
        // that no longer exists.
        if document.buffer_revision != pending.buffer_revision {
            return Err(LspError::StaleVersion);
        }
        match pending.query {
            Query::Definition(_) => Ok(LanguageOutcome::Definition {
                request,
                revision: pending.buffer_revision,
                locations: self.definition_locations(result)?,
            }),
            Query::Hover(_) => Ok(LanguageOutcome::Hover {
                request,
                revision: pending.buffer_revision,
                markup: hover_markup(result, self.config.registry, &mut self.highlighter)?,
            }),
            Query::Diagnostics => {
                debug_assert!(
                    false,
                    "the answer path routes a pull before this conversion runs"
                );
                Err(LspError::MalformedResponse)
            }
            Query::Format => {
                let mut budget = ArrayBudget::new(LSP_FORMAT_EDITS_MAX, LSP_FORMAT_EDITS_MAX);
                let raw: Vec<RawTextEdit> = deserialize_bounded_array(
                    result,
                    LSP_FORMAT_EDITS_MAX,
                    LspBound::FormatEdits,
                    &mut budget,
                )?;
                let edits: Vec<TextEdit> = raw
                    .into_iter()
                    .map(|edit| edit.into_edit(&document.mapping))
                    .collect::<Result<_, LspError>>()?;
                Ok(LanguageOutcome::Formatting {
                    request,
                    edits: FormatEdits::new(pending.path.clone(), pending.buffer_revision, edits),
                })
            }
        }
    }

    /// Converts one definition answer into contained workspace locations.
    ///
    /// A target outside the workspace root is offered only with
    /// [`DefinitionTargets::AnyFile`]. A
    /// target of a document that this session does not hold open keeps the
    /// column of the server, because no mirrored text holds the line that the
    /// column indexes. See `docs/language-services.md`.
    fn definition_locations(&self, result: &RawValue) -> Result<Vec<SourceLocation>, LspError> {
        let text = result.get().trim_start();
        let raw = if text.starts_with('[') {
            // One answer is one bounded message, which bounds the locations.
            serde_json::from_str::<Vec<RawLocation>>(result.get())
                .map_err(|_| LspError::MalformedResponse)?
        } else if text == "null" {
            Vec::new()
        } else {
            vec![
                serde_json::from_str::<RawLocation>(result.get())
                    .map_err(|_| LspError::MalformedResponse)?,
            ]
        };
        let unmirrored = DocumentMapping::Direct;
        Ok(raw
            .into_iter()
            .filter_map(|location| {
                let (uri, span) = location.parts();
                let path = match self.config.definition_targets {
                    DefinitionTargets::Workspace => self.config.root.path_from_uri(&uri),
                    DefinitionTargets::AnyFile => file_uri_path(&uri),
                }
                .ok()?;
                let mapping = self
                    .documents
                    .get(&path)
                    .map_or(&unmirrored, |document| &document.mapping);
                let span = mapping.span_to_document(span).ok()?;
                Some(SourceLocation { path, span })
            })
            .collect())
    }

    /// Converts one answer, and records the state that a pull keeps.
    ///
    /// A pull records the result identifier of its report, so the next pull of
    /// the same document may ask for the unchanged answer.
    fn answer(
        &mut self,
        pending: &PendingRequest,
        result: &RawValue,
    ) -> Result<Option<LanguageOutcome>, LspError> {
        if pending.query == Query::Diagnostics {
            return self.pulled_diagnostics(pending, result);
        }
        self.convert(pending, result).map(Some)
    }

    /// Reads one pulled diagnostic report.
    ///
    /// A full report publishes its items and records its result identifier. An
    /// unchanged report publishes nothing, so the editor keeps the set that it
    /// already holds for this server. The report may also carry a
    /// `relatedDocuments` member, and the session ignores it, because it pulls
    /// each open document on its own. See `docs/language-services.md`.
    fn pulled_diagnostics(
        &mut self,
        pending: &PendingRequest,
        result: &RawValue,
    ) -> Result<Option<LanguageOutcome>, LspError> {
        let report: PulledReport =
            serde_json::from_str(result.get()).map_err(|_| LspError::MalformedResponse)?;
        if let Some(result_id) = report.result_id.as_deref() {
            enforce(
                result_id.len(),
                LSP_RESULT_ID_BYTES_MAX,
                LspBound::ResultIdBytes,
            )?;
        }
        let loading = self.load == Some(ServerLoad::Loading);
        let asks = self.asks_for_reports();
        let outcome = {
            let server = self.config.id.server();
            let document = self
                .documents
                .get_mut(&pending.path)
                .ok_or(LspError::DocumentNotOpen)?;
            // The buffer changed after the request, so the report describes text
            // that no longer exists.
            if document.buffer_revision != pending.buffer_revision {
                return Err(LspError::StaleVersion);
            }
            if report.kind == UNCHANGED_REPORT {
                // A loading server says nothing about the text.
                if loading {
                    None
                } else {
                    // The previous set describes the newer text too.
                    Some(())
                }
            } else {
                let items = report.items.as_deref().ok_or(LspError::MalformedResponse)?;
                let raw: Vec<RawDiagnostic> =
                    serde_json::from_str(items.get()).map_err(|_| LspError::MalformedResponse)?;
                // Every diagnostic records its producer, exactly as a published
                // set does, so a merge names the server that found each problem.
                let diagnostics = raw
                    .into_iter()
                    .map(|diagnostic| diagnostic.into_diagnostic(server, &document.mapping))
                    .collect::<Result<Vec<_>, LspError>>()?;
                // An empty report of a loading server, or one that the server
                // answered before it was ready, says nothing about the text.
                // Its result identifier must not stand for it either.
                if diagnostics.is_empty() && (loading || document.pull_due.is_some()) {
                    return Ok(None);
                }
                document.pulled = diagnostics;
                Some(())
            }
            .map(|()| {
                document.reported = Some(document.buffer_revision);
                let state = if asks {
                    document.report_state()
                } else {
                    ReportState::Unrequested
                };
                LanguageOutcome::Diagnostics(DiagnosticSet::new(
                    pending.path.clone(),
                    document.buffer_revision,
                    document.both_sets(),
                    state,
                ))
            })
        };
        self.record_result_id(&pending.path, report.result_id);
        Ok(outcome)
    }

    /// Records the result identifier that the next pull of one document sends.
    fn record_result_id(&mut self, path: &Path, result_id: Option<String>) {
        if let Some(document) = self.documents.get_mut(path) {
            document.result_id = result_id;
        }
    }

    /// Publishes the answer of one pull that the session asked for.
    ///
    /// No editor request waits for this answer. An obsolete pull leaves the
    /// previous set and reports nothing, because a later pull follows. Every
    /// other failure is a [`LanguageOutcome::PullFailed`]. A fatal failure ends
    /// the session attempt.
    async fn report_pull(
        &mut self,
        path: &Path,
        result: Result<Option<LanguageOutcome>, LspError>,
    ) -> Result<(), LspError> {
        match result {
            Ok(None) => Ok(()),
            Ok(Some(outcome)) => self.publish(outcome).await,
            Err(error) if error.is_fatal() => Err(error),
            Err(LspError::StaleVersion | LspError::DocumentNotOpen) => Ok(()),
            Err(error) => {
                if let Some(document) = self.documents.get_mut(path) {
                    document.reported = None;
                }
                let path = path.to_path_buf();
                self.publish(LanguageOutcome::PullFailed { path, error })
                    .await
            }
        }
    }

    /// Asks again for one document whose pull the server gave up.
    ///
    /// The repeat takes the settle delay of a change, so a server that keeps
    /// cancelling meets one request for each delay. A pull that is already due
    /// wins. A loading server is asked when it reports that it is ready.
    fn cancelled_pull(&mut self, path: &Path, wanted: bool) {
        if !wanted || self.load == Some(ServerLoad::Loading) {
            return;
        }
        if let Some(document) = self.documents.get_mut(path) {
            document
                .pull_due
                .get_or_insert_with(|| Instant::now() + LSP_DIAGNOSTIC_PULL_DELAY);
        }
    }

    /// Reports whether this session asks for its diagnostics.
    fn pulls(&self) -> bool {
        matches!(self.diagnostics, DiagnosticsModel::Pull { .. })
    }

    /// Reports whether this session asks for a report of each new text. A
    /// server that accepts no change notification holds no new text.
    fn asks_for_reports(&self) -> bool {
        self.pulls() && self.synchronization != SynchronizationMode::None
    }

    /// Makes one pull of every open document due.
    ///
    /// The server asks for this with `workspace/diagnostic/refresh`.
    fn schedule_every_pull(&mut self) {
        if !self.pulls() {
            return;
        }
        let due = Instant::now();
        for document in self.documents.values_mut() {
            document.pull_due = Some(due);
        }
    }

    /// Sends every pull that is due.
    async fn fire_pulls(&mut self) -> Result<(), LspError> {
        let DiagnosticsModel::Pull { identifier } = &self.diagnostics else {
            return Ok(());
        };
        let identifier = identifier.clone();
        let now = Instant::now();
        let due: Vec<PathBuf> = self
            .documents
            .iter()
            .filter(|(_, document)| document.is_pull_due(now))
            .map(|(path, _)| path.clone())
            .collect();
        for path in due {
            self.pull(&path, identifier.as_deref()).await?;
        }
        Ok(())
    }

    /// Asks the server for the diagnostics of one document.
    ///
    /// The request carries the provider identifier of the capability and the
    /// result identifier of the previous report, so the server may answer that
    /// the previous set is unchanged. It replaces the pull of this document
    /// that still runs, as Neovim does.
    async fn pull(&mut self, path: &Path, identifier: Option<&str>) -> Result<(), LspError> {
        self.end_requests(
            || LspError::Cancelled,
            |pending| pending.id.is_none() && pending.path.as_path() == path,
        )
        .await?;
        let Some(document) = self.documents.get(path) else {
            return Ok(());
        };
        let buffer_revision = document.buffer_revision;
        let mut params = json!({ "textDocument": { "uri": document.uri } });
        if let Some(identifier) = identifier {
            params["identifier"] = Value::String(identifier.to_owned());
        }
        if let Some(result_id) = document.result_id.clone() {
            params["previousResultId"] = Value::String(result_id);
        }
        let protocol_id = self
            .writer
            .request(Query::Diagnostics.method(), params)
            .await?;
        self.pending.insert(
            protocol_id,
            PendingRequest {
                id: None,
                path: path.to_path_buf(),
                buffer_revision,
                query: Query::Diagnostics,
                deadline: None,
            },
        );
        if let Some(document) = self.documents.get_mut(path) {
            document.pull_due = None;
        }
        Ok(())
    }

    /// Fails every request that passed its deadline.
    ///
    /// Only a format of the editor has a deadline.
    async fn expire(&mut self) -> Result<(), LspError> {
        let now = Instant::now();
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.deadline.is_some_and(|deadline| deadline <= now))
            .map(|(protocol_id, _)| *protocol_id)
            .collect();
        for protocol_id in expired {
            let Some(pending) = self.pending.remove(&protocol_id) else {
                continue;
            };
            // The server keeps working unless the client withdraws the request.
            self.writer
                .notify("$/cancelRequest", json!({ "id": protocol_id }))
                .await?;
            if let Some(request) = pending.id {
                self.publish(LanguageOutcome::Failed {
                    request: Some(request),
                    error: LspError::Timeout,
                })
                .await?;
            }
        }
        Ok(())
    }

    /// Returns the earliest deadline of the waiting requests and the due pulls.
    fn next_deadline(&self) -> Option<Instant> {
        let requests = self.pending.values().filter_map(|pending| pending.deadline);
        let pulls = self
            .documents
            .values()
            .filter_map(|document| document.pull_due);
        requests.chain(pulls).min()
    }

    /// Publishes one value, or reports the typed failure of one request.
    ///
    /// A fatal failure ends the attempt. Every other failure belongs to one
    /// request, and the session continues.
    async fn report(
        &mut self,
        request: Option<LanguageRequestId>,
        result: Result<Option<LanguageOutcome>, LspError>,
    ) -> Result<(), LspError> {
        match result {
            Ok(None) => Ok(()),
            Ok(Some(outcome)) => self.publish(outcome).await,
            Err(error) if error.is_fatal() => {
                // The attempt ends on this error, and the question that met it
                // is not in the pending map.
                if let Some(request) = request {
                    end_stopped(self.events, self.config.id, request, &self.cancellation).await;
                }
                Err(error)
            }
            Err(error) => {
                let outcome = match request {
                    Some(_) => LanguageOutcome::Failed { request, error },
                    None => LanguageOutcome::Refused { error },
                };
                self.publish(outcome).await
            }
        }
    }

    /// Sends one result to the editor.
    ///
    /// The send waits for queue space. It never blocks the terminal event loop,
    /// because the event loop is the reader of that queue.
    async fn publish(&mut self, outcome: LanguageOutcome) -> Result<(), LspError> {
        deliver(self.events, self.config.id, outcome, &self.cancellation).await
    }
}

/// Waits until one deadline, or forever when no request waits.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// The `kind` value of a report that repeats the previous set.
const UNCHANGED_REPORT: &str = "unchanged";

/// The wire shape of one pulled diagnostic report.
///
/// The shape names no `relatedDocuments` member, so the session never parses
/// one and allocates nothing for it. See `docs/language-services.md`.
#[derive(Debug, Deserialize)]
struct PulledReport {
    /// `full` for a complete report, and `unchanged` for the previous set.
    #[serde(default)]
    kind: String,
    /// The identifier that the next pull of this document repeats.
    #[serde(default, rename = "resultId")]
    result_id: Option<String>,
    /// The unparsed items of a full report.
    #[serde(default)]
    items: Option<Box<RawValue>>,
}

/// The wire shape of one workspace configuration request.
#[derive(Debug, Deserialize)]
struct ConfigurationParams {
    /// The unparsed items of the request.
    items: Box<RawValue>,
}

/// The wire shape of one requested configuration section.
#[derive(Debug, Deserialize)]
struct ConfigurationItem {
    /// The section name, which may be absent or empty.
    #[serde(default)]
    section: Option<String>,
}

/// Reads the bounded items of one workspace configuration request.
///
/// # Errors
///
/// Returns [`LspError::MalformedResponse`] for another shape, and
/// [`LspError::Bounds`] above [`LSP_CONFIGURATION_ITEMS_MAX`].
fn configuration_items(params: Option<&RawValue>) -> Result<Vec<ConfigurationItem>, LspError> {
    let params = params.ok_or(LspError::MalformedResponse)?;
    let params: ConfigurationParams =
        serde_json::from_str(params.get()).map_err(|_| LspError::MalformedResponse)?;
    let mut budget = ArrayBudget::new(LSP_CONFIGURATION_ITEMS_MAX, LSP_CONFIGURATION_ITEMS_MAX);
    deserialize_bounded_array(
        &params.items,
        LSP_CONFIGURATION_ITEMS_MAX,
        LspBound::ConfigurationItems,
        &mut budget,
    )
}

/// Returns the declared value of one requested configuration section.
///
/// An absent section and an empty section both name the complete object, which
/// is the shape that the protocol defines. A section that the object does not
/// hold answers the null value.
fn configuration_section(settings: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|section| !section.is_empty()) else {
        return settings.clone();
    };
    let mut value = settings;
    for part in section.split('.') {
        match value.get(part) {
            Some(member) => value = member,
            None => return Value::Null,
        }
    }
    value.clone()
}

/// The wire shape of one diagnostics notification.
#[derive(Debug, Deserialize)]
struct PublishedDiagnostics {
    uri: String,
    #[serde(default)]
    version: Option<i64>,
    diagnostics: Box<RawValue>,
}

/// The wire shape of one definition target.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawLocation {
    /// A plain location, which names the document and the range.
    Direct { uri: String, range: ProtocolSpan },
    /// A location link, which names the target document and its range.
    Link {
        #[serde(rename = "targetUri")]
        target_uri: String,
        #[serde(rename = "targetSelectionRange")]
        target_selection_range: ProtocolSpan,
    },
}

impl RawLocation {
    /// Returns the URI and the range of the target.
    fn parts(self) -> (String, ProtocolSpan) {
        match self {
            Self::Direct { uri, range } => (uri, range),
            Self::Link {
                target_uri,
                target_selection_range,
            } => (target_uri, target_selection_range),
        }
    }
}

/// Returns the text of one hover answer and the markup that covers it.
fn hover_markup(
    result: &RawValue,
    registry: LanguageRegistry,
    highlighter: &mut SyntaxHighlighter,
) -> Result<Option<MarkupText>, LspError> {
    let value: Value =
        serde_json::from_str(result.get()).map_err(|_| LspError::MalformedResponse)?;
    let Some(contents) = value.get("contents") else {
        return Ok(None);
    };
    hover_contents(contents, registry, highlighter)
}

/// Returns the answer of one hover `contents` value.
///
/// The protocol allows a string, a marked block, a markup block, or an array of
/// those. One reader serves every shape and answers the one kind that covers
/// the complete text. See `docs/language-services.md`.
fn hover_contents(
    contents: &Value,
    registry: LanguageRegistry,
    highlighter: &mut SyntaxHighlighter,
) -> Result<Option<MarkupText>, LspError> {
    let mut answer = HoverAnswer::default();
    // One answer is one bounded message, which bounds the text.
    answer.append(contents);
    Ok(answer.finish(registry, highlighter))
}

/// The collected parts of one hover answer and the kind that covers them.
#[derive(Debug, Default)]
struct HoverAnswer {
    /// The parts, one part on each line.
    text: String,
    /// The kind of the parts so far, or `None` while no part arrived.
    kind: Option<MarkupKind>,
}

impl HoverAnswer {
    /// Appends every part of one hover content value.
    fn append(&mut self, contents: &Value) {
        match contents {
            // A bare string is the deprecated `MarkedString`, which the
            // protocol defines as markdown.
            Value::String(value) => self.push(value, MarkupKind::Markdown),
            Value::Object(object) => {
                if let Some((part, kind)) = hover_part(object) {
                    self.push(&part, kind);
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.append(value);
                }
            }
            _ => {}
        }
    }

    /// Appends one part and keeps the parts on separate lines.
    fn push(&mut self, part: &str, kind: MarkupKind) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(part);
        self.kind = Some(match self.kind {
            Some(seen) => seen.merged(kind),
            None => kind,
        });
    }

    /// Returns the trimmed answer, or `None` when no part carried text.
    ///
    /// A markdown answer also carries its document, with the code of each fence
    /// named. This session runs off the terminal event loop, so the highlight
    /// of a fence runs here and the float paints a finished value.
    ///
    /// A plain text carries an empty document, because a markdown parse of a
    /// plain text removes the characters that mark up a document.
    fn finish(
        self,
        registry: LanguageRegistry,
        highlighter: &mut SyntaxHighlighter,
    ) -> Option<MarkupText> {
        let text = self.text.trim().to_owned();
        if text.is_empty() {
            return None;
        }
        debug_assert!(
            self.kind.is_some(),
            "a text of this answer arrived with one part, and every part names its kind"
        );
        let kind = self.kind.unwrap_or(MarkupKind::PlainText);
        let document = match kind {
            MarkupKind::Markdown => MarkupDocument::parse(&text).highlighted(registry, highlighter),
            MarkupKind::PlainText => MarkupDocument::default(),
        };
        Some(MarkupText {
            kind,
            text,
            document,
        })
    }
}

/// Returns the text and the markup kind of one hover object part.
///
/// `MarkupContent` names its kind and carries its text unchanged. The
/// deprecated object form of `MarkedString` names a `language` instead, and the
/// protocol defines that form as one fenced markdown code block, so the reader
/// writes that fence. An object that names neither is no shape of the protocol,
/// so it takes plain text, which loses no character. An object without a
/// `value` carries no text at all.
fn hover_part(object: &Map<String, Value>) -> Option<(String, MarkupKind)> {
    let Some(Value::String(value)) = object.get("value") else {
        return None;
    };
    if let Some(Value::String(name)) = object.get("kind")
        && let Some(kind) = MarkupKind::from_protocol(name)
    {
        return Some((value.clone(), kind));
    }
    if let Some(Value::String(language)) = object.get("language") {
        let fence = "`".repeat(fence_backticks(value));
        return Some((
            format!("{fence}{language}\n{value}\n{fence}"),
            MarkupKind::Markdown,
        ));
    }
    Some((value.clone(), MarkupKind::PlainText))
}

/// Returns the number of backticks that one fence around `value` needs.
///
/// CommonMark closes a fence at the first line that holds as many backticks as
/// the opening one, so a fence around a text that holds backticks must be
/// longer than the longest run inside that text.
fn fence_backticks(value: &str) -> usize {
    /// The backticks of the shortest fence of CommonMark.
    const FENCE_BACKTICKS_MIN: usize = 3;

    let mut longest = 0_usize;
    let mut run = 0_usize;
    for character in value.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest.saturating_add(1).max(FENCE_BACKTICKS_MIN)
}

#[cfg(all(test, feature = "all-grammars"))]
#[path = "session_tests.rs"]
mod tests;
