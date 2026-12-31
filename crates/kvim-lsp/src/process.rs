//! The child process, the handshake, and the shutdown of one server session.
//! Adapted from ReviewGraph (MIT), src/analysis/lsp.rs.
//!
//! One session owns one server process. This module starts that process, reads
//! its frames in one task, drains its standard error in a second task, runs the
//! `initialize` handshake, and ends the process inside a deadline.
//!
//! [`ServerProcess`] owns the child. Dropping the value stops both reader tasks
//! and requests best-effort process termination. Explicit close keeps both
//! readers alive through graceful exit, then bounds forced termination and
//! reaping, so a cancelled caller leaves no untracked process.
//!
//! The module speaks the protocol only. The caller supplies the program, the
//! arguments, the working directory, the initialization options, and the
//! workspace settings as data, so no code in this file names one server
//! product. See `docs/language-services.md`.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::encoding::{PositionEncoding, TextMirroring};
use crate::protocol::{
    LspBound, LspError, ProtocolReader, ProtocolWriter, RpcEnvelope, RpcId, WorkspaceRoot, enforce,
};
use crate::server_request::answer_server;

/// The largest executable name in one launch request, in bytes.
pub const LSP_SERVER_PROGRAM_BYTES_MAX: usize = 4 * 1024;

/// The largest number of arguments in one launch request.
pub const LSP_SERVER_ARGUMENTS_MAX: usize = 64;

/// The largest single argument in one launch request, in bytes.
pub const LSP_SERVER_ARGUMENT_BYTES_MAX: usize = 16 * 1024;

/// The largest executable and argument data in one launch request, in bytes.
pub const LSP_SERVER_COMMAND_BYTES_MAX: usize = 64 * 1024;

/// The bytes of the standard error of one server attempt that the caller
/// records.
///
/// A server that fails names its cause in its first lines, so this bound holds
/// that cause. The reader drains every further byte of that attempt and records
/// none of it. A server that writes without limit therefore still runs, and it
/// costs bounded memory. See `docs/language-services.md`.
pub const LSP_STDERR_BYTES_MAX: usize = 64 * 1024;

/// The bytes that one recorded standard error line keeps.
///
/// One line of a server log names one state. A log entry clips one line
/// further, so this bound protects the reader from a stream that carries no
/// line break.
pub const LSP_STDERR_LINE_BYTES_MAX: usize = 1024;

/// The bytes that one read of the standard error takes.
///
/// The value is the size of one read buffer, not a bound on the recorded text.
/// [`LSP_STDERR_BYTES_MAX`] and [`LSP_STDERR_LINE_BYTES_MAX`] bound that text.
const STDERR_CHUNK_BYTES: usize = 4 * 1024;

/// The frames that the reader task holds for the session.
///
/// The reader task owns the byte stream, so no cancelled future can drop a
/// partly read frame and desynchronize that stream. This bound holds the frames
/// that the session did not read yet.
pub const LSP_ENVELOPE_QUEUE_CAPACITY: usize = 256;

/// The largest result identifier that one pulled report may carry, in bytes.
///
/// The identifier of a diagnostic provider passes the same bound, because a
/// session repeats it in every pull. See `docs/language-services.md`.
pub const LSP_RESULT_ID_BYTES_MAX: usize = 256;

/// The deadline of the `shutdown` and `exit` sequence.
pub const LSP_SHUTDOWN_DEADLINE: Duration = Duration::from_millis(250);

/// The deadline for forced termination, reaping, and task cleanup.
///
/// This budget starts only after graceful cleanup ends or immediate cleanup
/// begins. Together with [`LSP_SHUTDOWN_DEADLINE`], it remains below the
/// project close deadline.
pub const LSP_FORCED_CLEANUP_DEADLINE: Duration = Duration::from_millis(250);

/// Why Kvim closes one server process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerCloseIntent {
    /// Protocol `shutdown` and `exit` completed before this absolute deadline.
    Graceful {
        /// The absolute deadline shared with the protocol shutdown sequence.
        deadline: time::Instant,
    },
    /// The attempt failed before a graceful protocol shutdown completed.
    Immediate,
}

/// A typed failure from bounded server-process cleanup.
#[derive(Debug, thiserror::Error)]
pub enum ServerCleanupError {
    /// Waiting for and reaping the process failed.
    #[error(transparent)]
    Wait(#[from] ServerWaitError),
    /// Requesting forced termination failed.
    #[error(transparent)]
    Terminate(#[from] ServerTerminateError),
    /// Forced cleanup passed its absolute deadline.
    #[error("forced language server cleanup exceeded its deadline")]
    ForcedTimeout,
}

/// The stream that one session writes its messages to.
pub type ServerInput = Box<dyn AsyncWrite + Send + Unpin>;

/// The frames that the reader task of one server delivers.
///
/// A `None` element never arrives. The channel closes after the stream ended or
/// after one bound stopped the reader.
pub type Envelopes = mpsc::Receiver<Result<RpcEnvelope, LspError>>;

/// One recorded fact about the server process of one session.
///
/// A report changes no document and no request. A caller records it in its log,
/// so a reader finds the cause of a failure that the protocol never names.
///
/// # Examples
///
/// ```
/// use kvim_lsp::{LSP_STDERR_LINE_BYTES_MAX, ServerReport};
///
/// let report = ServerReport::Output("error: no toolchain".to_owned());
/// let ServerReport::Output(line) = &report else { unreachable!() };
/// assert!(line.len() <= LSP_STDERR_LINE_BYTES_MAX);
/// ```
#[derive(Debug)]
pub enum ServerReport {
    /// The handshake completed, so the server serves its documents.
    Started,
    /// The server wrote one line to its standard error.
    ///
    /// The line holds at most [`LSP_STDERR_LINE_BYTES_MAX`] bytes.
    Output(String),
    /// The output of one attempt passed [`LSP_STDERR_BYTES_MAX`].
    ///
    /// The recorder keeps no further line of that attempt. It still drains the
    /// stream, so the server never blocks on a full pipe.
    OutputBound,
    /// Bounded process cleanup failed after the attempt outcome was decided.
    CleanupFailed(ServerCleanupError),
}

/// A validated, owned command for one language-server attempt.
///
/// Signature: `ServerLaunchRequest::new(OsString, Vec<OsString>, WorkspaceRoot)
/// -> Result<ServerLaunchRequest, LspError>`. The request preserves argument
/// order and owns the validated absolute root. It rejects an empty program,
/// more than [`LSP_SERVER_ARGUMENTS_MAX`] arguments, and values above the
/// published program, argument, or aggregate byte bounds.
///
/// The same request reaches [`ServerLauncher::launch`] for the first attempt
/// and every later attempt. Start failures preserve their `io::Error` source.
///
/// # Examples
///
/// ```
/// use std::{ffi::OsString, path::PathBuf};
/// use kvim_lsp::{ServerLaunchRequest, WorkspaceRoot};
/// let root = WorkspaceRoot::new(PathBuf::from("/work/project"))?;
/// let request = ServerLaunchRequest::new(
///     OsString::from("rust-analyzer"), vec![OsString::from("--stdio")], root,
/// )?;
/// assert_eq!(request.program(), "rust-analyzer");
/// assert_eq!(request.arguments(), [OsString::from("--stdio")]);
/// # Ok::<(), kvim_lsp::LspError>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerLaunchRequest {
    program: OsString,
    arguments: Vec<OsString>,
    root: WorkspaceRoot,
}

impl ServerLaunchRequest {
    /// Validates and owns one executable, its ordered arguments, and its root.
    pub fn new(
        program: OsString,
        arguments: Vec<OsString>,
        root: WorkspaceRoot,
    ) -> Result<Self, LspError> {
        let program_bytes = program.as_encoded_bytes().len();
        if program_bytes == 0 {
            return Err(LspError::EmptyProgram);
        }
        enforce(
            program_bytes,
            LSP_SERVER_PROGRAM_BYTES_MAX,
            LspBound::ServerProgramBytes,
        )?;
        enforce(
            arguments.len(),
            LSP_SERVER_ARGUMENTS_MAX,
            LspBound::ServerArguments,
        )?;
        let mut command_bytes = program_bytes;
        for argument in &arguments {
            let argument_bytes = argument.as_encoded_bytes().len();
            enforce(
                argument_bytes,
                LSP_SERVER_ARGUMENT_BYTES_MAX,
                LspBound::ServerArgumentBytes,
            )?;
            command_bytes = command_bytes
                .checked_add(argument_bytes)
                .ok_or(LspError::Bounds {
                    measure: LspBound::ServerCommandBytes,
                    limit: LSP_SERVER_COMMAND_BYTES_MAX,
                    actual: usize::MAX,
                })?;
        }
        enforce(
            command_bytes,
            LSP_SERVER_COMMAND_BYTES_MAX,
            LspBound::ServerCommandBytes,
        )?;
        Ok(Self {
            program,
            arguments,
            root,
        })
    }

    /// Returns the executable exactly as supplied.
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Returns the arguments in command order.
    #[must_use]
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments
    }

    /// Returns the validated workspace root used as the working directory.
    #[must_use]
    pub const fn root(&self) -> &WorkspaceRoot {
        &self.root
    }
}

/// A process-start failure from a [`ServerLauncher`].
#[derive(Debug, thiserror::Error)]
pub enum ServerLaunchError {
    /// The requested executable is unavailable on this host.
    #[error("the language server executable is not installed")]
    Unavailable(#[source] io::Error),
    /// The requested executable exists but could not start.
    #[error("the language server process could not start")]
    Start(#[source] io::Error),
}

/// A failure while waiting for a launched server.
#[derive(Debug, thiserror::Error)]
#[error("the language server process could not be waited for")]
pub struct ServerWaitError(#[source] pub io::Error);

/// A failure while requesting termination of a launched server.
#[derive(Debug, thiserror::Error)]
#[error("the language server process could not be terminated")]
pub struct ServerTerminateError(#[source] pub io::Error);

/// The boxed future returned by [`ServerProcessHandle::wait`].
///
/// The future owns its wait operation. Kvim creates it once and keeps polling
/// the same value across graceful and forced cleanup.
pub type ServerWait =
    Pin<Box<dyn Future<Output = Result<ExitStatus, ServerWaitError>> + Send + 'static>>;

/// The boxed future returned by [`ServerProcessHandle::terminate`].
pub type ServerTerminate<'a> =
    Pin<Box<dyn Future<Output = Result<(), ServerTerminateError>> + Send + 'a>>;

/// The owning lifecycle capability of one launched server.
///
/// `wait(&mut self) -> ServerWait` transfers the single wait-and-reap future.
/// `terminate(&mut self) -> ServerTerminate<'_>` requests forced termination
/// without consuming that wait. Implementations must initiate best-effort
/// process termination from `Drop`; asynchronous cleanup is not cancellation
/// safe by itself. Wait and termination errors retain their `io::Error` source.
pub trait ServerProcessHandle: Send {
    /// Transfers the process's single wait-and-reap operation to Kvim.
    ///
    /// Kvim calls this exactly once. The returned future must remain the sole
    /// owner of reaping even when a graceful deadline expires.
    fn wait(&mut self) -> ServerWait;
    /// Requests process termination without consuming the later wait.
    fn terminate(&mut self) -> ServerTerminate<'_>;
}

/// All streams and lifecycle ownership of one launched server.
///
/// An external launcher transfers standard input, standard output, standard
/// error, and one [`ServerProcessHandle`] to Kvim. Kvim drains standard error
/// within published bounds, but diagnostics outcomes never disclose it.
/// Standard error and cleanup facts are available only through process reports.
/// The lifecycle must meet the termination-on-drop contract.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
/// use kvim_lsp::{LaunchedServer, ServerProcessHandle, ServerTerminate, ServerWait};
/// use std::process::ExitStatus;
/// use tokio::io::duplex;
///
/// struct FixtureLifecycle(Arc<AtomicBool>);
/// impl Drop for FixtureLifecycle {
///     fn drop(&mut self) {
///         // The fixture records its synchronous best-effort termination request.
///         self.0.store(true, Ordering::Relaxed);
///     }
/// }
/// impl ServerProcessHandle for FixtureLifecycle {
///     fn wait(&mut self) -> ServerWait {
///         Box::pin(async { std::future::pending::<Result<ExitStatus, _>>().await })
///     }
///     fn terminate(&mut self) -> ServerTerminate<'_> { Box::pin(async { Ok(()) }) }
/// }
/// let cleanup_requested = Arc::new(AtomicBool::new(false));
/// let (input, _) = duplex(64);
/// let (output, _) = duplex(64);
/// let (errors, _) = duplex(64);
/// let launched = LaunchedServer::new(
///     input, output, errors, FixtureLifecycle(cleanup_requested.clone()),
/// );
/// drop(launched);
/// assert!(cleanup_requested.load(Ordering::Relaxed));
/// ```
pub struct LaunchedServer {
    input: ServerInput,
    output: Box<dyn AsyncRead + Send + Unpin>,
    errors: Box<dyn AsyncRead + Send + Unpin>,
    lifecycle: Box<dyn ServerProcessHandle>,
}

impl LaunchedServer {
    /// Transfers the three streams and one lifecycle capability to Kvim.
    #[must_use]
    pub fn new(
        input: impl AsyncWrite + Send + Unpin + 'static,
        output: impl AsyncRead + Send + Unpin + 'static,
        errors: impl AsyncRead + Send + Unpin + 'static,
        lifecycle: impl ServerProcessHandle + 'static,
    ) -> Self {
        Self {
            input: Box::new(input),
            output: Box::new(output),
            errors: Box::new(errors),
            lifecycle: Box::new(lifecycle),
        }
    }
}

/// Starts one validated language-server request.
///
/// One launcher instance receives the exact request for the initial attempt and
/// every later attempt. It must return fresh streams and
/// lifecycle ownership on each successful call. Kvim, not the launcher, owns
/// protocol shutdown, restart, deadlines, standard-error bounds, and reaping.
pub trait ServerLauncher: Send {
    /// Starts exactly the supplied request.
    fn launch(
        &mut self,
        request: &ServerLaunchRequest,
    ) -> Result<LaunchedServer, ServerLaunchError>;
}

/// The default Tokio child-process launcher.
///
/// It fixes standard input, standard output, and standard error to pipes. It
/// starts the server in a process group of its own, and a forced end reaches
/// each process of that group, so no program that the server started
/// survives. It enables `kill_on_drop`, and its lifecycle separates terminate
/// from wait and reap. Kvim first gives graceful protocol `shutdown` and `exit` one absolute
/// [`LSP_SHUTDOWN_DEADLINE`]. It then bounds forced termination and reaping by
/// [`LSP_FORCED_CLEANUP_DEADLINE`]. Nix wrapping, sandboxing, environment, and
/// executable selection remain host policy outside Kvim.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultServerLauncher;

impl ServerLauncher for DefaultServerLauncher {
    fn launch(
        &mut self,
        request: &ServerLaunchRequest,
    ) -> Result<LaunchedServer, ServerLaunchError> {
        let mut command = Command::new(request.program());
        command
            .args(request.arguments())
            .current_dir(request.root().path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The server leads its own process group, so the end of the server
        // also reaches the programs that it started, such as `cargo`.
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|source| match source.kind() {
            io::ErrorKind::NotFound => ServerLaunchError::Unavailable(source),
            _ => ServerLaunchError::Start(source),
        })?;
        let input = child
            .stdin
            .take()
            .expect("the launcher configures piped stdin");
        let output = child
            .stdout
            .take()
            .expect("the launcher configures piped stdout");
        let errors = child
            .stderr
            .take()
            .expect("the launcher configures piped stderr");
        Ok(LaunchedServer::new(
            input,
            output,
            errors,
            TokioServerHandle::new(child),
        ))
    }
}

struct TokioServerHandle {
    commands: mpsc::Sender<TokioLifecycleCommand>,
    waited: Option<oneshot::Receiver<Result<ExitStatus, io::Error>>>,
}

enum TokioLifecycleCommand {
    Terminate(oneshot::Sender<Result<(), io::Error>>),
    Drop,
}

impl TokioServerHandle {
    fn new(mut child: Child) -> Self {
        let group = child.id();
        let (commands, mut requests) = mpsc::channel(2);
        let (waited_tx, waited) = oneshot::channel();
        tokio::spawn(async move {
            let result = loop {
                tokio::select! {
                    result = child.wait() => break result,
                    request = requests.recv() => match request {
                        Some(TokioLifecycleCommand::Terminate(answer)) => {
                            kill_group(group);
                            let _ = answer.send(child.start_kill());
                        }
                        Some(TokioLifecycleCommand::Drop) | None => {
                            kill_group(group);
                            let _ = child.start_kill();
                        }
                    }
                }
            };
            let _ = waited_tx.send(result);

            // Keep answering termination after the single wait owner reaps the
            // child. Immediate cleanup can race with that exit, and termination
            // of an already-reaped child is an idempotent success.
            while let Some(request) = requests.recv().await {
                match request {
                    TokioLifecycleCommand::Terminate(answer) => {
                        let _ = answer.send(Ok(()));
                    }
                    TokioLifecycleCommand::Drop => break,
                }
            }
        });
        Self {
            commands,
            waited: Some(waited),
        }
    }
}

/// Ends every process of the group that one server leads.
///
/// The call runs while kvim has not collected the server, so the system still
/// reserves the group number and no other process can hold it. A group that
/// is gone already needs nothing, so the result is not read.
#[cfg(unix)]
fn kill_group(group: Option<u32>) {
    let group = group
        .and_then(|group| i32::try_from(group).ok())
        .and_then(rustix::process::Pid::from_raw);
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
}

/// Only Unix has process groups, and macOS and Linux are the supported
/// platforms. The forced end of the server itself follows this call.
#[cfg(not(unix))]
fn kill_group(_group: Option<u32>) {}

impl Drop for TokioServerHandle {
    fn drop(&mut self) {
        let _ = self.commands.try_send(TokioLifecycleCommand::Drop);
    }
}

impl ServerProcessHandle for TokioServerHandle {
    fn wait(&mut self) -> ServerWait {
        let waited = self.waited.take().expect("Kvim takes one wait future");
        Box::pin(async move {
            waited
                .await
                .map_err(|stopped| {
                    ServerWaitError(io::Error::other(format!(
                        "process wait owner stopped: {stopped}"
                    )))
                })?
                .map_err(ServerWaitError)
        })
    }

    fn terminate(&mut self) -> ServerTerminate<'_> {
        let commands = self.commands.clone();
        Box::pin(async move {
            let (answer, result) = oneshot::channel();
            commands
                .send(TokioLifecycleCommand::Terminate(answer))
                .await
                .map_err(|stopped| {
                    ServerTerminateError(io::Error::other(format!(
                        "process lifecycle owner stopped: {stopped}"
                    )))
                })?;
            result
                .await
                .map_err(|stopped| {
                    ServerTerminateError(io::Error::other(format!(
                        "process termination answer stopped: {stopped}"
                    )))
                })?
                .map_err(ServerTerminateError)
        })
    }
}

/// The byte streams of one server attempt.
///
/// The streams are trait objects, because a session runs over the pipes of a
/// child process in an editor and over an in-memory pair in a test.
pub struct Transport {
    input: ServerInput,
    output: Box<dyn AsyncRead + Send + Unpin>,
    /// The standard error of the child, which one background task drains.
    ///
    /// A prepared stream pair holds no standard error, so a test transport
    /// carries `None` and the attempt starts no recorder.
    errors: Option<Box<dyn AsyncRead + Send + Unpin>>,
    lifecycle: Option<Box<dyn ServerProcessHandle>>,
}

impl Transport {
    /// Creates one caller-supplied transport over bounded asynchronous streams.
    ///
    /// The caller owns any remote endpoint and its lifecycle. Kvim owns these
    /// stream halves after this call. The streams use Tokio's asynchronous I/O
    /// traits because the protocol reader must retain a partly read frame across
    /// cancellation.
    #[must_use]
    pub fn new(
        input: impl AsyncWrite + Send + Unpin + 'static,
        output: impl AsyncRead + Send + Unpin + 'static,
    ) -> Self {
        Self {
            input: Box::new(input),
            output: Box::new(output),
            errors: None,
            lifecycle: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Transport {
    /// Creates one transport over a prepared stream pair.
    ///
    /// The pair carries no child and no standard error, so a session over it
    /// starts no process. Only a test builds this value.
    #[must_use]
    pub fn prepared(
        input: impl AsyncWrite + Send + Unpin + 'static,
        output: impl AsyncRead + Send + Unpin + 'static,
    ) -> Self {
        Self::new(input, output)
    }
}

/// Creates the transport of each session attempt.
///
/// `process(request)` uses [`DefaultServerLauncher`].
/// `process_with(request, launcher)` transfers child lifecycle ownership to
/// Kvim. `custom(factory)` transfers fresh streams only; the caller continues
/// to own and stop any remote process or embedded server. One factory serves
/// the initial attempt and every later one.
pub enum TransportFactory {
    /// Start a validated request through an owned launcher.
    Process {
        /// The validated request reused for each attempt.
        request: ServerLaunchRequest,
        /// The launcher reused for each attempt.
        launcher: Box<dyn ServerLauncher>,
    },
    /// Ask caller-owned code for the transport of each attempt.
    ///
    /// The callback runs once for the initial connection and once for each
    /// restart. It may connect a socket, open an embedded server, or return any
    /// other bounded asynchronous byte streams without starting a child.
    ///
    /// The caller must return fresh stream ownership for each call. The caller
    /// also owns the remote endpoint lifecycle and must stop it when the stream
    /// closes. Kvim bounds parsed frames and its envelope queue, but the caller
    /// must bound buffering and work before bytes reach these streams. Return a
    /// typed [`LspError`] without replacing its source when connection fails.
    Custom(Box<dyn FnMut() -> Result<Transport, LspError> + Send>),
    /// Take the next prepared stream pair, which only tests supply.
    #[cfg(any(test, feature = "test-support"))]
    Prepared(Vec<Transport>),
}

impl TransportFactory {
    /// Creates a process factory with the default Tokio launcher.
    #[must_use]
    pub fn process(request: ServerLaunchRequest) -> Self {
        Self::process_with(request, DefaultServerLauncher)
    }

    /// Creates a process factory with a caller-supplied reusable launcher.
    ///
    /// The factory invokes the same launcher for each attempt. The launcher
    /// receives the exact validated request and transfers fresh streams and
    /// lifecycle ownership each time.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::{ffi::OsString, path::PathBuf};
    /// use kvim_lsp::{DefaultServerLauncher, ServerLaunchRequest, TransportFactory, WorkspaceRoot};
    /// let root = WorkspaceRoot::new(PathBuf::from("/work/project"))?;
    /// let request = ServerLaunchRequest::new(OsString::from("server"), vec![], root)?;
    /// let _factory = TransportFactory::process_with(request, DefaultServerLauncher);
    /// # Ok::<(), kvim_lsp::LspError>(())
    /// ```
    #[must_use]
    pub fn process_with(
        request: ServerLaunchRequest,
        launcher: impl ServerLauncher + 'static,
    ) -> Self {
        Self::Process {
            request,
            launcher: Box::new(launcher),
        }
    }

    /// Creates a restartable stream-only factory.
    ///
    /// Kvim owns each returned stream but never owns the remote lifecycle.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_lsp::{LspError, Transport, TransportFactory};
    /// use tokio::io::duplex;
    /// let mut endpoints = vec![duplex(64).0];
    /// let _factory = TransportFactory::custom(move || {
    ///     let endpoint = endpoints.pop().ok_or(LspError::NotInstalled)?;
    ///     let (output, input) = tokio::io::split(endpoint);
    ///     Ok(Transport::new(input, output))
    /// });
    /// # Ok::<(), LspError>(())
    /// ```
    #[must_use]
    pub fn custom(create: impl FnMut() -> Result<Transport, LspError> + Send + 'static) -> Self {
        Self::Custom(Box::new(create))
    }

    /// Creates the transport of the next attempt.
    ///
    /// # Errors
    ///
    /// Process factories return [`LspError::Unavailable`] when their launcher
    /// cannot find the executable. They return [`LspError::Spawn`] for other
    /// launch failures. Both variants preserve the launcher's operating-system
    /// source. Stream-only custom factories return their supplied error.
    /// Exhausted prepared test transports return [`LspError::NotInstalled`].
    fn create(&mut self) -> Result<Transport, LspError> {
        match self {
            Self::Process { request, launcher } => {
                let LaunchedServer {
                    input,
                    output,
                    errors,
                    lifecycle,
                } = launcher.launch(request).map_err(|error| match error {
                    ServerLaunchError::Unavailable(source) => LspError::Unavailable(source),
                    ServerLaunchError::Start(source) => LspError::Spawn(source),
                })?;
                Ok(Transport {
                    input,
                    output,
                    errors: Some(errors),
                    lifecycle: Some(lifecycle),
                })
            }
            Self::Custom(create) => create(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Prepared(prepared) => {
                if prepared.is_empty() {
                    return Err(LspError::NotInstalled);
                }
                Ok(prepared.remove(0))
            }
        }
    }
}

/// The framed byte streams of one running server.
///
/// The two members stand apart, because one session writes while it waits for
/// the next frame. A caller destructures the value and keeps both halves.
pub struct ServerStreams {
    /// The writer of every request and every notification of the session.
    pub writer: ProtocolWriter<ServerInput>,
    /// The frames that the reader task delivers.
    pub envelopes: Envelopes,
}

/// One running language server and the tasks that read it.
///
/// The value owns the child process, the frame reader, and the standard-error
/// recorder. Dropping it aborts both tasks and requests best-effort termination,
/// so no cancelled caller leaves an untracked process. [`ServerProcess::close`]
/// preserves both readers through graceful exit, then bounds forced cleanup.
pub struct ServerProcess {
    /// The lifecycle capability, or `None` after close started.
    lifecycle: Option<Box<dyn ServerProcessHandle>>,
    /// The nonblocking report sink shared with the standard-error task.
    report: Box<dyn Fn(ServerReport) + Send>,
    /// The task that reads one frame after another.
    reader: JoinHandle<()>,
    /// The task that writes the queued frames to the server.
    writer: JoinHandle<()>,
    /// The task that drains the standard error, or `None` for a prepared pair.
    errors: Option<JoinHandle<()>>,
}

impl ServerProcess {
    /// Starts the next attempt of one session and returns its byte streams.
    ///
    /// `report` receives every recorded fact about the process. The call never
    /// waits, because the standard-error task calls it while it drains the
    /// pipe, and a call that waits would fill that pipe and stop the child.
    ///
    /// # Errors
    ///
    /// Process launch returns [`LspError::Unavailable`] when the launcher
    /// cannot find the executable. Other process launch failures return
    /// [`LspError::Spawn`]. Both preserve their operating-system source.
    /// Stream-only custom transports return their supplied error. An exhausted
    /// prepared test transport returns [`LspError::NotInstalled`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::ffi::OsString;
    /// use std::path::PathBuf;
    ///
    /// use kvim_lsp::{LspError, ServerLaunchRequest, ServerProcess, TransportFactory, WorkspaceRoot};
    ///
    /// # async fn open() -> Result<(), LspError> {
    /// let root = WorkspaceRoot::new(PathBuf::from("/work/project"))?;
    /// let request = ServerLaunchRequest::new(OsString::from("rust-analyzer"), Vec::new(), root)?;
    /// let mut factory = TransportFactory::process(request);
    /// let (process, streams) = ServerProcess::open(&mut factory, |report| {
    ///     eprintln!("{report:?}");
    /// })?;
    /// drop(streams);
    /// process.close(kvim_lsp::ServerCloseIntent::Immediate).await;
    /// # Ok(())
    /// # }
    /// ```
    pub fn open<F>(
        factory: &mut TransportFactory,
        report: F,
    ) -> Result<(Self, ServerStreams), LspError>
    where
        F: Fn(ServerReport) + Clone + Send + 'static,
    {
        let Transport {
            input,
            output,
            errors,
            lifecycle,
        } = factory.create()?;
        // The standard error of the child needs a reader from the first byte,
        // because a pipe that nobody drains fills and stops the child. See
        // `docs/language-services.md`.
        let errors = errors.map(|stream| tokio::spawn(record_errors(stream, report.clone())));
        let (sender, envelopes) = mpsc::channel(LSP_ENVELOPE_QUEUE_CAPACITY);
        // The session hands each frame to a queue and never waits for the
        // pipe. A server that stops reading therefore holds this task alone.
        let (frames, queued) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write_frames(input, queued, sender.clone()));
        // The frame reader owns its stream in one task, so no cancelled future
        // can drop a partly read frame and desynchronize the stream.
        let reader = tokio::spawn(read_envelopes(ProtocolReader::new(output), sender));
        let process = Self {
            lifecycle,
            report: Box::new(report),
            reader,
            writer,
            errors,
        };
        let input: ServerInput = Box::new(QueuedInput { frames });
        let streams = ServerStreams {
            writer: ProtocolWriter::new(input),
            envelopes,
        };
        Ok((process, streams))
    }

    /// Ends the process with the supplied lifecycle intent.
    ///
    /// Graceful cleanup preserves the frame reader while it waits on the
    /// absolute protocol deadline. Immediate cleanup skips that wait. Forced
    /// termination, reaping, and task joins share one later absolute deadline.
    pub async fn close(mut self, intent: ServerCloseIntent) {
        let Some(mut lifecycle) = self.lifecycle.take() else {
            let deadline = time::Instant::now() + LSP_FORCED_CLEANUP_DEADLINE;
            if time::timeout_at(deadline, &mut self.reader).await.is_err() {
                self.reader.abort();
            }
            // The remote end had the same time to take the last frames.
            self.writer.abort();
            if let Some(mut task) = self.errors.take()
                && time::timeout_at(deadline, &mut task).await.is_err()
            {
                task.abort();
            }
            return;
        };

        let mut wait = lifecycle.wait();
        let mut forced_deadline = None;
        let mut wait_finished = false;
        let exited = match intent {
            ServerCloseIntent::Graceful { deadline } => {
                match time::timeout_at(deadline, &mut wait).await {
                    Ok(Ok(_)) => {
                        wait_finished = true;
                        true
                    }
                    Ok(Err(error)) => {
                        wait_finished = true;
                        (self.report)(ServerReport::CleanupFailed(error.into()));
                        false
                    }
                    Err(_) => false,
                }
            }
            ServerCloseIntent::Immediate => false,
        };

        if !exited {
            let deadline = time::Instant::now() + LSP_FORCED_CLEANUP_DEADLINE;
            forced_deadline = Some(deadline);
            let mut timeout_reported = false;
            match time::timeout_at(deadline, lifecycle.terminate()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    (self.report)(ServerReport::CleanupFailed(error.into()));
                }
                Err(_) => {
                    (self.report)(ServerReport::CleanupFailed(
                        ServerCleanupError::ForcedTimeout,
                    ));
                    timeout_reported = true;
                }
            }
            if !wait_finished {
                match time::timeout_at(deadline, &mut wait).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        (self.report)(ServerReport::CleanupFailed(error.into()));
                    }
                    Err(_) if !timeout_reported => {
                        (self.report)(ServerReport::CleanupFailed(
                            ServerCleanupError::ForcedTimeout,
                        ));
                    }
                    Err(_) => {}
                }
            }
        }

        self.reader.abort();
        // The process ended, so no frame that still waits can reach it.
        self.writer.abort();
        if let Some(mut task) = self.errors.take() {
            // A descendant can inherit the pipe after the owned process was
            // reaped. Give the recorder one bounded join budget of its own,
            // then abort it deterministically.
            let deadline = forced_deadline
                .unwrap_or_else(|| time::Instant::now() + LSP_FORCED_CLEANUP_DEADLINE);
            if time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
        if let Some(errors) = self.errors.as_ref() {
            errors.abort();
        }
        // Dropping the lifecycle invokes its mandatory best-effort termination
        // contract. A cancelled session therefore leaves no untracked child.
    }
}

/// The change notification that one session sends.
///
/// The handshake selects the mode from the `textDocumentSync` capability of the
/// server. See `docs/language-services.md`.
///
/// # Examples
///
/// ```
/// use kvim_lsp::{SynchronizationMode, TextMirroring};
///
/// // A full synchronization sends the complete text, so its session mirrors
/// // the text that the server holds.
/// assert_eq!(SynchronizationMode::Full.mirroring(), TextMirroring::Present);
/// assert_eq!(SynchronizationMode::Incremental.mirroring(), TextMirroring::Absent);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SynchronizationMode {
    /// The server accepts no change notification.
    None,
    /// The server receives the complete text of the document.
    Full,
    /// The server receives one range for each change.
    Incremental,
}

impl SynchronizationMode {
    /// The capability value of a full synchronization.
    const FULL: u64 = 1;

    /// The capability value of an incremental synchronization.
    const INCREMENTAL: u64 = 2;

    /// Reads the mode that one capability value names.
    ///
    /// The protocol defines the value 0 as no synchronization, and it reserves
    /// no further value, so every other number also sends no change. A wrong
    /// number must never send a change that the server reads as another shape.
    const fn from_kind(kind: u64) -> Self {
        match kind {
            Self::FULL => Self::Full,
            Self::INCREMENTAL => Self::Incremental,
            _ => Self::None,
        }
    }

    /// Reports whether one document of this session mirrors its text.
    ///
    /// A full synchronization sends the complete text of every change, and the
    /// session builds that text from the mirror.
    #[must_use]
    pub const fn mirroring(self) -> TextMirroring {
        match self {
            Self::Full => TextMirroring::Present,
            Self::None | Self::Incremental => TextMirroring::Absent,
        }
    }
}

/// The model that carries the diagnostics of one session.
///
/// The handshake selects the model from the `diagnosticProvider` capability of
/// the server. See `docs/language-services.md`.
///
/// # Examples
///
/// ```
/// use kvim_lsp::DiagnosticsModel;
///
/// let push = DiagnosticsModel::Push;
/// assert_eq!(push.identifier(), None);
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiagnosticsModel {
    /// The server publishes one set without a request.
    Push,
    /// The client asks, and the server answers one report.
    Pull {
        /// The provider identifier that every request repeats, when the
        /// capability names one.
        identifier: Option<String>,
    },
}

impl DiagnosticsModel {
    /// Returns the provider identifier that every pull of this model repeats.
    ///
    /// A push model and a pull capability without an identifier both answer
    /// `None`, so one accessor serves both.
    #[must_use]
    pub fn identifier(&self) -> Option<&str> {
        match self {
            Self::Push => None,
            Self::Pull { identifier } => identifier.as_deref(),
        }
    }
}

/// What one `textDocument/didSave` notification carries.
///
/// The handshake selects the value from the `save` member of the
/// `textDocumentSync` capability. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveNotification {
    /// The notification names the document alone.
    Path,
    /// The notification also carries the saved text.
    Text,
}

/// Selects the save notification from the capability of one server.
///
/// `None` names a server that asks for no notification. The rule follows the
/// Neovim client: `true` and every object ask for it, and only `includeText`
/// asks for the text.
fn save_notification(capability: Option<&Value>) -> Option<SaveNotification> {
    match capability?.get("save")? {
        Value::Bool(true) => Some(SaveNotification::Path),
        Value::Object(options) => Some(
            if options.get("includeText").and_then(Value::as_bool) == Some(true) {
                SaveNotification::Text
            } else {
                SaveNotification::Path
            },
        ),
        _ => None,
    }
}

/// The notification that reports whether a server finished loading.
///
/// The notification is an extension of `rust-analyzer`. kvim declares the
/// `experimental.serverStatusNotification` capability for it.
pub const SERVER_STATUS_METHOD: &str = "experimental/serverStatus";

/// Reads whether one server status reports a server that can answer.
///
/// A server can answer when it is quiescent and its health is not `error`.
/// `None` names another shape, which reports nothing.
///
/// # Examples
///
/// ```
/// use serde_json::value::RawValue;
///
/// let params = RawValue::from_string(r#"{"health":"ok","quiescent":false}"#.to_owned())?;
/// assert_eq!(kvim_lsp::server_is_ready(Some(&params)), Some(false));
/// assert_eq!(kvim_lsp::server_is_ready(None), None);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[must_use]
pub fn server_is_ready(params: Option<&RawValue>) -> Option<bool> {
    let params: Value = serde_json::from_str(params?.get()).ok()?;
    let quiescent = params.get("quiescent")?.as_bool()?;
    Some(quiescent && params.get("health").and_then(Value::as_str) != Some("error"))
}

/// What one server confirmed in its handshake.
///
/// The values belong to one server attempt, so a restart reads them again. See
/// `docs/language-services.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerCapabilities {
    save: Option<SaveNotification>,
    encoding: PositionEncoding,
    synchronization: SynchronizationMode,
    diagnostics: DiagnosticsModel,
}

impl ServerCapabilities {
    /// Returns what a save notification carries, or `None` when the server asks
    /// for none.
    #[must_use]
    pub const fn save(&self) -> Option<SaveNotification> {
        self.save
    }

    /// Returns the position encoding that the handshake negotiated.
    #[must_use]
    pub const fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    /// Returns the change notification that the handshake selected.
    #[must_use]
    pub const fn synchronization(&self) -> SynchronizationMode {
        self.synchronization
    }

    /// Returns the diagnostic model that the handshake selected.
    #[must_use]
    pub const fn diagnostics(&self) -> &DiagnosticsModel {
        &self.diagnostics
    }
}

/// What one client declares in its handshake.
///
/// Every member is data of the caller. The handshake sends what these members
/// name, so no code of this crate names one server product.
pub struct Handshake<'a> {
    /// The containment boundary of every path and every `file` URI.
    pub root: &'a WorkspaceRoot,
    /// The initialization options that the caller declared.
    pub options: &'a Value,
    /// The workspace settings that the caller declared, or `None`.
    ///
    /// A declaration that names settings opens the configuration channel of
    /// its session: the handshake declares the client capability, and the
    /// handshake sends one notification. See `docs/language-services.md`.
    pub settings: Option<&'a Value>,
}

/// Whether one handshake completed or the caller cancelled it.
pub enum HandshakeOutcome {
    /// The server confirmed its capabilities, so the session may serve.
    Ready(ServerCapabilities),
    /// The caller cancelled the session before the server answered.
    Cancelled,
}

/// Declares the client capabilities and negotiates the position encoding.
///
/// The call has no deadline, as in Neovim: a cold server can index a large
/// workspace before it answers (D-023). `cancellation` ends the wait. The call
/// answers every server request meanwhile, so no request can stall the server.
///
/// # Errors
///
/// Returns [`LspError::UnsupportedEncoding`] when the server confirms an encoding that
/// the client never offered, [`LspError::MalformedResponse`] for another
/// answer, and the transport failures of the streams.
pub async fn initialize(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
    declaration: &Handshake<'_>,
    cancellation: &CancellationToken,
) -> Result<HandshakeOutcome, LspError> {
    let negotiation = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Ok(HandshakeOutcome::Cancelled),
        result = negotiate(writer, envelopes, declaration) => result,
    };
    negotiation.map(HandshakeOutcome::Ready)
}

/// Sends `initialize`, reads the capabilities, and opens the session.
async fn negotiate(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
    declaration: &Handshake<'_>,
) -> Result<ServerCapabilities, LspError> {
    let root_uri = declaration.root.root_uri()?;
    // kvim declares the configuration capability only while its declaration
    // names settings, because a session without settings still reports the
    // request of a server as an unknown method.
    let configuration = declaration.settings.is_some();
    let id = writer
        .request(
            "initialize",
            json!({
                // A server ends itself when this process is gone, as with
                // Neovim, which sends its own process number too.
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "general": {
                        "positionEncodings":
                            PositionEncoding::OFFERED.map(PositionEncoding::as_str),
                    },
                    // A server sends `$/progress` only after the client
                    // declares that it shows work-done progress.
                    "window": { "workDoneProgress": true },
                    "workspace": {
                        "configuration": configuration,
                        "didChangeConfiguration": { "dynamicRegistration": false },
                        // The session answers the refresh request of a pull
                        // server and asks for every open document again.
                        "diagnostics": { "refreshSupport": true },
                    },
                    // A loading server answers with empty values, so kvim asks
                    // for the report of that state.
                    "experimental": { "serverStatusNotification": true },
                    "textDocument": {
                        "synchronization": {
                            "dynamicRegistration": false,
                            "didSave": true,
                        },
                        "publishDiagnostics": { "versionSupport": true },
                        "definition": {
                            "dynamicRegistration": false,
                            "linkSupport": true,
                        },
                        "hover": {
                            "dynamicRegistration": false,
                            // The order names the preference of the client,
                            // and the float renders markdown.
                            "contentFormat": ["markdown", "plaintext"],
                        },
                        "formatting": { "dynamicRegistration": false },
                    },
                },
                "initializationOptions": declaration.options,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
            }),
        )
        .await?;
    let result = await_response(writer, envelopes, id, declaration.settings).await?;
    let answer: Value = serde_json::from_str(result.get()).map_err(LspError::Json)?;
    // kvim measures every column in UTF-8 bytes, and the protocol measures one
    // column in UTF-16 code units unless the server confirms UTF-8. The session
    // records the answer and converts every column against it.
    let encoding = PositionEncoding::from_result(
        answer
            .pointer("/capabilities/positionEncoding")
            .and_then(Value::as_str),
    )?;
    // The server decides what one change notification carries. kvim sends the
    // complete text to a server that asks for a full synchronization, and one
    // range for each change to a server that asks for an incremental one.
    let synchronization = synchronization_mode(answer.pointer("/capabilities/textDocumentSync"));
    let save = save_notification(answer.pointer("/capabilities/textDocumentSync"));
    // A server that advertises a diagnostic provider answers the request of the
    // client instead of publishing a set on its own.
    let diagnostics = diagnostics_model(answer.pointer("/capabilities/diagnosticProvider"))?;
    writer.notify("initialized", json!({})).await?;
    if let Some(settings) = declaration.settings {
        writer
            .notify(
                "workspace/didChangeConfiguration",
                json!({ "settings": settings }),
            )
            .await?;
    }
    Ok(ServerCapabilities {
        save,
        encoding,
        synchronization,
        diagnostics,
    })
}

/// Sends `shutdown` and `exit` in the order that the protocol requires.
///
/// The call carries [`LSP_SHUTDOWN_DEADLINE`]. The project supervisor uses the
/// same absolute budget for protocol shutdown and graceful process exit.
///
/// # Errors
///
/// Returns [`LspError::Timeout`] after the deadline,
/// [`LspError::MalformedResponse`] when the server answers another value than
/// the null that the protocol requires, and the transport failures of the
/// streams.
pub async fn shutdown(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
) -> Result<(), LspError> {
    shutdown_until(
        writer,
        envelopes,
        time::Instant::now() + LSP_SHUTDOWN_DEADLINE,
    )
    .await
}

/// Sends protocol shutdown within a caller-owned absolute cleanup budget.
pub(crate) async fn shutdown_until(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
    deadline: time::Instant,
) -> Result<(), LspError> {
    time::timeout_at(deadline, exit(writer, envelopes))
        .await
        .unwrap_or(Err(LspError::Timeout))
}

/// Runs the `shutdown` request and the `exit` notification.
async fn exit(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
) -> Result<(), LspError> {
    let id = writer.request("shutdown", Value::Null).await?;
    let result = await_response(writer, envelopes, id, None).await?;
    // The protocol requires exactly null here. Another value means that the
    // server did not accept the shutdown.
    if result.get().trim() != "null" {
        return Err(LspError::MalformedResponse);
    }
    writer.notify("exit", Value::Null).await
}

/// Waits for one response and answers every server request meanwhile.
async fn await_response(
    writer: &mut ProtocolWriter<ServerInput>,
    envelopes: &mut Envelopes,
    expected: u64,
    settings: Option<&Value>,
) -> Result<Box<RawValue>, LspError> {
    loop {
        let envelope = envelopes.recv().await.ok_or(LspError::Stopped)??;
        if let Some(method) = envelope.method {
            if let Some(id) = envelope.id {
                // A refresh has no document to pull for yet.
                answer_server(writer, id, &method, envelope.params.as_deref(), settings).await?;
            }
            continue;
        }
        let Some(RpcId::Unsigned(id)) = envelope.id else {
            continue;
        };
        if id != expected {
            continue;
        }
        writer.settle(id);
        if let Some(error) = envelope.error {
            return Err(error.to_error());
        }
        return envelope.result.ok_or(LspError::MalformedResponse);
    }
}

/// Selects the change notification from the capability of one server.
///
/// The protocol carries `textDocumentSync` as one number, or as one object that
/// names that number in its `change` member. An absent capability, an absent
/// `change` member, and every number that is not 1 or 2 all name no
/// synchronization, which is the value that the protocol defines. See
/// `docs/language-services.md`.
fn synchronization_mode(capability: Option<&Value>) -> SynchronizationMode {
    let Some(capability) = capability else {
        return SynchronizationMode::None;
    };
    let kind = match capability {
        Value::Object(options) => options.get("change").and_then(Value::as_u64),
        other => other.as_u64(),
    };
    kind.map_or(SynchronizationMode::None, SynchronizationMode::from_kind)
}

/// Selects the diagnostic model from the capability of one server.
///
/// A server that advertises a diagnostic provider answers the request of the
/// client instead of publishing a set on its own. See
/// `docs/language-services.md`.
///
/// # Errors
///
/// Returns [`LspError::Bounds`] for a provider identifier above
/// [`LSP_RESULT_ID_BYTES_MAX`].
fn diagnostics_model(provider: Option<&Value>) -> Result<DiagnosticsModel, LspError> {
    let Some(provider) = provider.filter(|provider| !provider.is_null()) else {
        return Ok(DiagnosticsModel::Push);
    };
    let identifier = provider.get("identifier").and_then(Value::as_str);
    if let Some(identifier) = identifier {
        enforce(
            identifier.len(),
            LSP_RESULT_ID_BYTES_MAX,
            LspBound::ResultIdBytes,
        )?;
    }
    Ok(DiagnosticsModel::Pull {
        identifier: identifier.map(str::to_owned),
    })
}

/// Reads frames until the stream ends or one bound stops the session.
async fn read_envelopes<R>(
    mut reader: ProtocolReader<R>,
    sender: mpsc::Sender<Result<RpcEnvelope, LspError>>,
) where
    R: AsyncRead + Unpin,
{
    loop {
        let envelope = reader.read_envelope().await;
        let failed = envelope.is_err();
        if sender.send(envelope).await.is_err() || failed {
            return;
        }
    }
}

/// The input of one session: a queue that takes every frame at once.
///
/// A write never waits for the server. Neovim queues its writes in the same
/// way and sets no bound, so this queue has none (D-007, D-022). A server that
/// stops reading costs the memory of the frames that its session still sends.
struct QueuedInput {
    frames: mpsc::UnboundedSender<Vec<u8>>,
}

impl AsyncWrite for QueuedInput {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        // The writer task ended, so the server takes no further frame.
        let sent = self.frames.send(bytes.to_vec());
        Poll::Ready(
            sent.map(|()| bytes.len())
                .map_err(|closed| io::Error::new(io::ErrorKind::BrokenPipe, closed)),
        )
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Writes the queued frames of one session to its server, in order.
///
/// The task has no deadline (D-023). It ends when the session drops its queue,
/// when the process closes, or when one write fails. A failed write reaches
/// the session as the failure of its message stream, so the attempt ends.
async fn write_frames(
    mut input: ServerInput,
    mut frames: mpsc::UnboundedReceiver<Vec<u8>>,
    failures: mpsc::Sender<Result<RpcEnvelope, LspError>>,
) {
    while let Some(frame) = frames.recv().await {
        let written = match input.write_all(&frame).await {
            Ok(()) => input.flush().await,
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            let _ = failures.send(Err(LspError::Io(error))).await;
            return;
        }
    }
}

/// Drains the standard error of one server and records a bounded part of it.
///
/// The task drains the stream until the stream ends. A child that writes to a
/// pipe that nobody reads blocks when the pipe fills. Several servers write to
/// their standard error while they run correctly.
///
/// Draining and recording carry two different bounds. The task records at most
/// [`LSP_STDERR_BYTES_MAX`] bytes of one attempt, and it drains every further
/// byte without recording it. See `docs/language-services.md`.
async fn record_errors<R, F>(mut stream: R, report: F)
where
    R: AsyncRead + Unpin,
    F: Fn(ServerReport),
{
    let mut chunk = [0_u8; STDERR_CHUNK_BYTES];
    let mut recorder = ErrorRecorder::new(report);
    loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        debug_assert!(read <= chunk.len(), "one read fills at most the chunk");
        recorder.take(&chunk[..read]);
    }
    recorder.finish();
}

/// The bounded recorder of the standard error of one server attempt.
///
/// The recorder holds one partial line and two counters. It never waits, so the
/// task that owns it always returns to the stream and the pipe never fills.
struct ErrorRecorder<F> {
    /// The sink of every recorded fact, which never waits.
    report: F,
    /// The bytes of the line that no line break ended yet.
    line: Vec<u8>,
    /// The bytes that the recorder already recorded.
    recorded: usize,
    /// Whether the recorded bytes passed [`LSP_STDERR_BYTES_MAX`].
    stopped: bool,
}

impl<F> ErrorRecorder<F>
where
    F: Fn(ServerReport),
{
    /// Creates the recorder of one attempt.
    fn new(report: F) -> Self {
        Self {
            report,
            line: Vec::new(),
            recorded: 0,
            stopped: false,
        }
    }

    /// Records the complete lines of one chunk and keeps the rest.
    ///
    /// The call returns at once after the recorder stopped, so the caller
    /// drains the stream at full speed.
    fn take(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            if self.stopped {
                return;
            }
            if byte == b'\n' {
                self.end_line();
            } else if self.line.len() < LSP_STDERR_LINE_BYTES_MAX {
                // A longer line loses its tail. The recorded start names the
                // state that the server reports.
                self.line.push(byte);
            }
        }
    }

    /// Records the line that the stream ended without a line break.
    fn finish(&mut self) {
        if !self.stopped {
            self.end_line();
        }
    }

    /// Records one complete line and starts the next one.
    fn end_line(&mut self) {
        debug_assert!(
            self.line.len() <= LSP_STDERR_LINE_BYTES_MAX,
            "every earlier byte left the line inside its bound"
        );
        let text = String::from_utf8_lossy(&self.line);
        let text = text.trim_end().to_owned();
        // The line break counts as one byte, so an empty line still moves the
        // recorder towards its bound.
        self.recorded = self.recorded.saturating_add(self.line.len() + 1);
        self.line.clear();
        if !text.is_empty() {
            (self.report)(ServerReport::Output(text));
        }
        if self.recorded >= LSP_STDERR_BYTES_MAX {
            self.stopped = true;
            (self.report)(ServerReport::OutputBound);
        }
    }
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
