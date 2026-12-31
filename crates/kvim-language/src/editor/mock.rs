//! The deterministic mock server that every language test drives.
//!
//! The mock speaks the framing layer, so a test covers the real protocol path.
//! No test starts a language server of the host system.
//!
//! Both the protocol tests of this crate and the editor wiring tests of
//! `kvim-tui` use this harness, so one mock server serves every layer.
//!
//! The module is a test seam, never editor behavior. A test build of this
//! crate always holds it, and the `test-support` feature publishes it for
//! `kvim-tui`.

use std::ffi::OsString;
use std::num::NonZeroU8;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use kvim_settings::IndentSettings;

use super::LanguageRegistry;
use super::session::{
    DefinitionTargets, FormatIndent, LanguageEvent, LanguageOutcome, LanguageServerHandle,
    SessionConfig, start,
};
use crate::server::{LanguageServerId, ServerFormatting};
use kvim_lsp::{
    ProjectId, ServerId, ServerLaunchRequest, TransportFactory, WorkspaceRoot, read_frame,
};

/// The prepared byte streams that [`pipe`] hands to one session.
///
/// A caller never builds this value, and it names no protocol detail. It
/// exists in the signatures of this module, so it must be reachable.
pub use kvim_lsp::Transport;

/// The capacity of one test pipe, in bytes.
///
/// Anchor: test support, not a product limit (D-022).
pub const PIPE_BYTES: usize = 1024 * 1024;

/// The result queue of every mock session.
///
/// Anchor: test support, not a product limit (D-022).
pub const TEST_EVENT_QUEUE_CAPACITY: usize = 256;

/// The guard that stops a broken test instead of hanging the suite.
///
/// Anchor: a guard that only ends a failing test is no product limit (D-022).
pub const TEST_DEADLINE: Duration = Duration::from_secs(30);

/// The workspace root of every session test.
pub const ROOT: &str = "/workspace";

/// The document of every session test.
pub const DOCUMENT: &str = "/workspace/src/main.rs";

/// The `file` URI of that document.
pub const DOCUMENT_URI: &str = "file:///workspace/src/main.rs";

/// The `textDocumentSync` capability of a full synchronization.
///
/// A server that answers this value receives the complete text of the document
/// in every `didChange`. See `docs/language-services.md`.
pub const FULL_SYNC: i64 = 1;

/// The `textDocumentSync` capability of an incremental synchronization.
///
/// A server that answers this value receives one range for each change. Almost
/// every installed server asks for this mode, so every handshake of this module
/// answers it unless the test names another value.
pub const INCREMENTAL_SYNC: i64 = 2;

/// The mock server side of one session.
pub struct MockServer {
    input: DuplexStream,
    output: DuplexStream,
}

impl MockServer {
    /// Reads the next message that the session sent.
    pub async fn read_message(&mut self) -> Value {
        let body = time::timeout(TEST_DEADLINE, read_frame(&mut self.output))
            .await
            .expect("the session sends a message before the test deadline")
            .expect("the session writes a valid frame");
        serde_json::from_slice(&body).expect("the session writes valid JSON")
    }

    /// Closes the input of the server, so the next write of the session fails.
    pub fn stop_reading(&mut self) {
        self.output = duplex(PIPE_BYTES).0;
    }

    /// Reads the next message and asserts its method.
    pub async fn expect(&mut self, method: &str) -> Value {
        let message = self.read_message().await;
        assert_eq!(message["method"], method, "unexpected message {message}");
        message
    }

    /// Writes one raw frame to the session.
    pub async fn send(&mut self, value: &Value) {
        let body = serde_json::to_vec(value).expect("the test value serializes");
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.input
            .write_all(header.as_bytes())
            .await
            .expect("the pipe accepts the header");
        self.input
            .write_all(&body)
            .await
            .expect("the pipe accepts the body");
        self.input.flush().await.expect("the pipe flushes");
    }

    /// Answers one request with a result.
    pub async fn respond(&mut self, id: &Value, result: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await;
    }

    /// Runs the handshake that every session starts with.
    ///
    /// The mock confirms UTF-8, so its session converts no column.
    pub async fn handshake(&mut self) {
        self.handshake_with(Some("utf-8")).await;
    }

    /// Runs the handshake and confirms one position encoding.
    ///
    /// `None` sends a result that names no encoding, which the protocol defines
    /// as UTF-16. The session then converts every column, so a test that drives
    /// the conversion path names this shape. The result asks for an incremental
    /// synchronization. See `docs/language-services.md`.
    pub async fn handshake_with(&mut self, encoding: Option<&str>) {
        let mut capabilities = match encoding {
            Some(encoding) => json!({ "positionEncoding": encoding }),
            None => json!({}),
        };
        capabilities["textDocumentSync"] = json!(INCREMENTAL_SYNC);
        self.handshake_capabilities(capabilities).await;
    }

    /// Runs the handshake and answers the exact capabilities of one result.
    ///
    /// A test that drives the document synchronization names this constructor,
    /// because the `textDocumentSync` capability decides what every `didChange`
    /// carries. See `docs/language-services.md`.
    pub async fn handshake_capabilities(&mut self, capabilities: Value) {
        let initialize = self.expect("initialize").await;
        let offered = &initialize["params"]["capabilities"]["general"]["positionEncodings"];
        assert_eq!(offered[0], "utf-8", "the client prefers UTF-8");
        assert_eq!(offered[1], "utf-16", "the client also offers UTF-16");
        self.respond(&initialize["id"], json!({ "capabilities": capabilities }))
            .await;
        self.expect("initialized").await;
    }

    /// Runs the handshake and advertises one diagnostic provider.
    ///
    /// The session then asks for the diagnostics of each document instead of
    /// waiting for a notification, and every request repeats `identifier`. See
    /// `docs/language-services.md`.
    pub async fn handshake_pulling(&mut self, identifier: &str) {
        let initialize = self.expect("initialize").await;
        self.respond(
            &initialize["id"],
            json!({
                "capabilities": {
                    "positionEncoding": "utf-8",
                    "textDocumentSync": INCREMENTAL_SYNC,
                    "diagnosticProvider": {
                        "identifier": identifier,
                        "interFileDependencies": false,
                        "workspaceDiagnostics": false,
                    },
                }
            }),
        )
        .await;
        self.expect("initialized").await;
    }
}

/// The editor side of one session under test.
pub struct Harness {
    handle: Option<LanguageServerHandle>,
    events: mpsc::Receiver<LanguageEvent>,
    /// The task that owns the mock server process.
    pub task: JoinHandle<()>,
}

impl Harness {
    /// Returns the handle of the running session.
    pub fn handle(&self) -> &LanguageServerHandle {
        self.handle
            .as_ref()
            .expect("the test keeps the handle until it drops it")
    }

    /// Waits for the next result.
    pub async fn next(&mut self) -> LanguageOutcome {
        self.next_event().await.outcome
    }

    /// Waits for the next result with the server that produced it.
    ///
    /// The call drops every server report, because a report carries no
    /// protocol answer and a protocol test never waits for one. A test of the
    /// reports names [`Harness::next_any`].
    pub async fn next_event(&mut self) -> LanguageEvent {
        loop {
            let event = self.next_any().await;
            if !matches!(event.outcome, LanguageOutcome::Reported(_)) {
                return event;
            }
        }
    }

    /// Waits for the next result of any kind, including a server report.
    pub async fn next_any(&mut self) -> LanguageEvent {
        time::timeout(TEST_DEADLINE, self.events.recv())
            .await
            .expect("the session answers before the test deadline")
            .expect("the session queue stays open")
    }

    /// Reads every event until the queue closes.
    ///
    /// The queue closes when the session and the task that collects its server
    /// have both ended, and the second task has no deadline (D-023), so the
    /// last facts of the server can arrive after the session stopped.
    pub async fn rest(&mut self) -> Vec<LanguageEvent> {
        let mut events = Vec::new();
        while let Some(event) = time::timeout(TEST_DEADLINE, self.events.recv())
            .await
            .expect("the queue closes before the test deadline")
        {
            events.push(event);
        }
        events
    }

    /// Drops the handle, so the session shuts the server down.
    pub fn stop(&mut self) {
        self.handle = None;
    }
}

/// Creates one connected stream pair.
pub fn pipe() -> (Transport, MockServer) {
    let (session_input, server_output) = duplex(PIPE_BYTES);
    let (server_input, session_output) = duplex(PIPE_BYTES);
    (
        Transport::prepared(session_input, session_output),
        MockServer {
            input: server_input,
            output: server_output,
        },
    )
}

/// The identity of the first mock server of the one mock adapter.
pub const SERVER: LanguageServerId = LanguageServerId::new("mock", 0, "mock");

/// The identity of the second mock server of the same mock adapter.
///
/// A test that drives two servers on one buffer names this identity for the
/// second session. The two servers share one adapter, so the merge rules of
/// `docs/language-services.md` apply to their answers, and this later
/// declaration loses every duplicate.
pub const OTHER_SERVER: LanguageServerId = LanguageServerId::new("mock", 1, "other");

/// Starts one session whose declaration names workspace settings.
///
/// A server that reads its behavior from the workspace configuration needs that
/// channel, so a test that drives it names this constructor. See
/// `docs/language-services.md`.
pub fn connected_with_settings(settings: Value) -> (Harness, MockServer) {
    let (transport, server) = pipe();
    let mut config = config(SERVER, PathBuf::from(ROOT), true);
    config.workspace_settings = Some(settings);
    let (events, receiver) = mpsc::channel(TEST_EVENT_QUEUE_CAPACITY);
    let (handle, task) = start(
        TransportFactory::Prepared(vec![transport]),
        config,
        events,
        CancellationToken::new(),
    );
    let harness = Harness {
        handle: Some(handle),
        events: receiver,
        task,
    };
    (harness, server)
}

/// Starts one session whose language indents with the given number of cells.
///
/// A real session resolves that width from its language adapter. The mock
/// server serves no adapter, so a test that drives the formatting options of
/// one language names the width here. See `docs/settings.md`.
pub fn connected_with_indent_columns(columns: NonZeroU8) -> (Harness, MockServer) {
    let (transport, server) = pipe();
    let mut config = config(SERVER, PathBuf::from(ROOT), true);
    config.indent = FormatIndent::for_language(&IndentSettings::default(), Some(columns));
    let (events, receiver) = mpsc::channel(TEST_EVENT_QUEUE_CAPACITY);
    let (handle, task) = start(
        TransportFactory::Prepared(vec![transport]),
        config,
        events,
        CancellationToken::new(),
    );
    let harness = Harness {
        handle: Some(handle),
        events: receiver,
        task,
    };
    (harness, server)
}

/// Creates the stable configuration of one session under test.
fn config(id: LanguageServerId, root: PathBuf, diagnostics_enabled: bool) -> SessionConfig {
    SessionConfig {
        definition_targets: DefinitionTargets::Workspace,
        id,
        // Every session of this harness belongs to one project, and the
        // declaration order of the identity names its server.
        project: ProjectId::FIRST,
        server_id: ServerId::new(id.order() as u64),
        language_id: "mock",
        server: "mock-server",
        formatting: ServerFormatting::Enabled,
        root: WorkspaceRoot::new(root).expect("the root is absolute"),
        options: json!({}),
        workspace_settings: None,
        // The mock server serves no adapter, so its width is the settings
        // fallback. A test that needs the width of a language names
        // [`connected_with_indent_columns`].
        indent: FormatIndent::for_language(&IndentSettings::default(), None),
        diagnostics_enabled,
        // A mock session answers for a real path of the workspace, so it names
        // the code of a fence exactly as a declared server does.
        registry: LanguageRegistry::first_release(),
    }
}

/// Starts one session whose result queue holds `capacity` results, and returns
/// the token that cancels it.
pub fn queued_session(transport: Transport, capacity: usize) -> (Harness, CancellationToken) {
    let (events, receiver) = mpsc::channel(capacity);
    let cancellation = CancellationToken::new();
    let (handle, task) = start(
        TransportFactory::Prepared(vec![transport]),
        config(SERVER, PathBuf::from(ROOT), true),
        events,
        cancellation.clone(),
    );
    let harness = Harness {
        handle: Some(handle),
        events: receiver,
        task,
    };
    (harness, cancellation)
}

/// Starts one session over prepared transports.
pub fn session(transports: Vec<Transport>, diagnostics_enabled: bool) -> Harness {
    session_at(PathBuf::from(ROOT), transports, diagnostics_enabled)
}

/// Starts one session over prepared transports and one workspace root.
///
/// An editor test needs a root that holds real files, so it names its own
/// temporary directory instead of the fixed protocol root.
pub fn session_at(root: PathBuf, transports: Vec<Transport>, diagnostics_enabled: bool) -> Harness {
    named_session_at(SERVER, root, transports, diagnostics_enabled)
}

/// Starts one session at one workspace root that also serves the files
/// outside that root, as the session of an editor with that reach does.
pub fn reaching_session_at(root: PathBuf, transport: Transport) -> Harness {
    let mut config = config(SERVER, root, true);
    config.definition_targets = DefinitionTargets::AnyFile;
    let (events, receiver) = mpsc::channel(TEST_EVENT_QUEUE_CAPACITY);
    let (handle, task) = start(
        TransportFactory::Prepared(vec![transport]),
        config,
        events,
        CancellationToken::new(),
    );
    Harness {
        handle: Some(handle),
        events: receiver,
        task,
    }
}

/// Starts one named session over prepared transports and one workspace root.
///
/// The name is the declaration identifier of the server, so a test that drives
/// two servers of one language gives each session its own identity.
pub fn named_session_at(
    server: LanguageServerId,
    root: PathBuf,
    transports: Vec<Transport>,
    diagnostics_enabled: bool,
) -> Harness {
    let (events, receiver) = mpsc::channel(TEST_EVENT_QUEUE_CAPACITY);
    let (handle, task) = start(
        TransportFactory::Prepared(transports),
        config(server, root, diagnostics_enabled),
        events,
        CancellationToken::new(),
    );
    Harness {
        handle: Some(handle),
        events: receiver,
        task,
    }
}

/// Starts one session over one real child process.
///
/// The child is no language server. A test that drives the standard error of a
/// server needs a real pipe and a real process. The prepared streams of this
/// module cannot give them, so every other test uses the mock server. See
/// `docs/language-services.md`.
pub fn process_session(program: &str, args: &[&str], root: PathBuf) -> Harness {
    let (events, receiver) = mpsc::channel(TEST_EVENT_QUEUE_CAPACITY);
    let (handle, task) = start(
        TransportFactory::process(
            ServerLaunchRequest::new(
                OsString::from(program),
                args.iter().map(OsString::from).collect(),
                WorkspaceRoot::new(root.clone()).expect("the process root is valid"),
            )
            .expect("the process request is valid"),
        ),
        config(SERVER, root, true),
        events,
        CancellationToken::new(),
    );
    Harness {
        handle: Some(handle),
        events: receiver,
        task,
    }
}

/// Starts one session that offers definition targets outside the root.
pub fn connected_to_any_file() -> (Harness, MockServer) {
    let (transport, server) = pipe();
    (reaching_session_at(PathBuf::from(ROOT), transport), server)
}

/// Starts one session over one transport and returns its mock server.
pub fn connected() -> (Harness, MockServer) {
    let (transport, server) = pipe();
    (session(vec![transport], true), server)
}
