//! The run of one external command and the capture of its output.
//! Adapted from ReviewGraph (MIT), src/runtime.rs.
//!
//! See `docs/responsiveness.md` for the bounds of each stream.

use rustix::io;
use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::io as std_io;
use std::io::ErrorKind;
use std::os::fd;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task;
use tokio_util::sync::CancellationToken;

use super::{RequestHandle, RuntimeError, RuntimeEvent, WorkKind, expired, publish, result_queue};

/// What one external command is for.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{OutputBound, ProcessPurpose, ProcessRequest};
///
/// let mut request = ProcessRequest::new("wl-copy", OutputBound::Bytes(0), OutputBound::Bytes(0));
/// assert_eq!(request.purpose, ProcessPurpose::Answer);
/// request.purpose = ProcessPurpose::Handover;
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProcessPurpose {
    /// The caller reads the output of the command.
    #[default]
    Answer,
    /// The command takes its standard input to an owner outside this process.
    ///
    /// The runtime captures no output, so the exit status arrives when the
    /// command ends, also when the command leaves a background process behind.
    /// The shutdown of the runtime does not cancel the command, and the drain
    /// waits for it. The cancellation of its request still applies, and so
    /// does a deadline that the caller named.
    Handover,
}

/// One captured stream of a command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputStream {
    /// The standard output.
    Stdout,
    /// The standard error.
    Stderr,
}

impl fmt::Display for OutputStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Stdout => "standard output",
            Self::Stderr => "standard error",
        })
    }
}

/// The bytes that the runtime captures from one stream of a command.
///
/// The runtime has no default and no maximum (D-022). Each request names the
/// bound of each stream at its construction, because only the caller knows
/// what the text is.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{OutputBound, ProcessRequest};
///
/// // The caller reads one path, and a path has a bound.
/// let request = ProcessRequest::new("git", OutputBound::Bytes(4097), OutputBound::Bytes(1024));
/// assert_eq!(request.stdout_bound, OutputBound::Bytes(4097));
/// assert_eq!(request.stderr_bound.bytes(), Some(1024));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputBound {
    /// The stream holds a text with this bound. [`OutputOverflow`] names what
    /// happens to a command that writes more.
    Bytes(usize),
    /// The stream has no byte bound. The caller states in a comment which
    /// structure bounds the output, such as the index that Git itself holds.
    Unbounded,
}

impl OutputBound {
    /// Returns the byte bound, or `None` for a stream without one.
    #[must_use]
    pub const fn bytes(self) -> Option<usize> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Unbounded => None,
        }
    }
}

/// What the runtime does when a command writes more than a stream bound.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{OutputBound, OutputOverflow, ProcessRequest};
///
/// let bound = OutputBound::Bytes(64 * 1024);
/// let mut request = ProcessRequest::new("rg", bound, bound);
/// assert_eq!(request.output_overflow, OutputOverflow::Fail);
/// // A list that can show its first part asks for the first part.
/// request.output_overflow = OutputOverflow::KeepPrefix;
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputOverflow {
    /// The request fails with [`RuntimeError::OutputLimit`].
    ///
    /// This is the rule for an answer that is only correct as a whole, such as
    /// a formatted document or a clipboard text.
    #[default]
    Fail,
    /// The runtime keeps each stream up to its bound, stops the command, and
    /// sets [`ProcessOutput::truncated`].
    ///
    /// This is the rule for a list whose first part is useful alone, such as
    /// the matches of a search.
    KeepPrefix,
}

/// One external command with a named bound for each captured stream.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{OutputBound, ProcessRequest};
///
/// let bound = OutputBound::Bytes(64 * 1024);
/// let mut request = ProcessRequest::new("rg", bound, bound);
/// request.args = vec!["--json".into(), "needle".into()];
/// // Only the cancellation of the request ends the run (D-023).
/// assert_eq!(request.deadline, None);
/// ```
#[derive(Clone, Debug)]
pub struct ProcessRequest {
    /// The command to run.
    pub program: OsString,
    /// The command arguments.
    pub args: Vec<OsString>,
    /// The working directory of the child.
    pub current_dir: Option<PathBuf>,
    /// The variables that the child must not inherit from this process.
    ///
    /// A caller drops every name that could redirect the command or make it
    /// start another program. The runtime drops these names before it applies
    /// [`ProcessRequest::child_variables`], so a name in both lists keeps the
    /// value that the caller chose.
    pub dropped_variables: Vec<OsString>,
    /// The variables that the child receives with an explicit value.
    pub child_variables: Vec<(OsString, OsString)>,
    /// The bytes that the runtime writes to standard input.
    ///
    /// The input has no bound of its own, because the caller already holds
    /// these bytes.
    pub stdin: Vec<u8>,
    /// The input that a worker builds before the command starts, instead of
    /// [`ProcessRequest::stdin`].
    ///
    /// A caller names it when the bytes cost a scan of a long text, so the
    /// event loop never builds them (`docs/large-files.md`).
    pub stdin_source: Option<ProcessInput>,
    /// The bound of the captured standard output.
    pub stdout_bound: OutputBound,
    /// The bound of the captured standard error.
    pub stderr_bound: OutputBound,
    /// What happens when the command writes more than a stream bound.
    pub output_overflow: OutputOverflow,
    /// The deadline for the complete run, or `None` for a run that only its
    /// cancellation ends (D-023). A caller names a deadline only when its
    /// value has an anchor.
    pub deadline: Option<Duration>,
    /// Whether the caller reads an answer or hands its input over.
    pub purpose: ProcessPurpose,
}

impl ProcessRequest {
    /// Creates a request without a deadline from the bound of each stream.
    #[must_use]
    pub fn new(
        program: impl Into<OsString>,
        stdout_bound: OutputBound,
        stderr_bound: OutputBound,
    ) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            current_dir: None,
            dropped_variables: Vec::new(),
            child_variables: Vec::new(),
            stdin: Vec::new(),
            stdin_source: None,
            stdout_bound,
            stderr_bound,
            output_overflow: OutputOverflow::Fail,
            deadline: None,
            purpose: ProcessPurpose::Answer,
        }
    }
}

/// The standard input of one command that a worker builds.
///
/// The runtime calls the builder on a blocking thread before the command
/// starts. A builder that returns `None`, for example after a cancelled read,
/// ends the request with [`RuntimeError::ProcessWrite`], and no command starts.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{OutputBound, ProcessInput, ProcessRequest};
///
/// let mut request = ProcessRequest::new("cat", OutputBound::Bytes(64), OutputBound::Bytes(64));
/// request.stdin_source = Some(ProcessInput::new(|| Some(b"text".to_vec())));
/// assert!(request.stdin.is_empty());
/// let input = request.stdin_source.as_ref().and_then(ProcessInput::build);
/// assert_eq!(input.as_deref(), Some(&b"text"[..]));
/// ```
#[derive(Clone)]
pub struct ProcessInput(Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>);

impl ProcessInput {
    /// Creates the input from its builder.
    #[must_use]
    pub fn new(build: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self(Arc::new(build))
    }

    /// Builds the bytes. The call can block, so only a worker calls it.
    #[must_use]
    pub fn build(&self) -> Option<Vec<u8>> {
        (self.0)()
    }
}

impl fmt::Debug for ProcessInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ProcessInput")
    }
}

/// Returns the standard input of `process`, built on a blocking thread when
/// the request names a builder.
pub(crate) async fn input_bytes(process: &ProcessRequest) -> Result<Cow<'_, [u8]>, RuntimeError> {
    let Some(source) = process.stdin_source.clone() else {
        return Ok(Cow::Borrowed(&process.stdin));
    };
    task::spawn_blocking(move || source.build())
        .await
        .map_err(RuntimeError::WorkerFailure)?
        .map(Cow::Owned)
        .ok_or_else(|| {
            RuntimeError::ProcessWrite(std_io::Error::other("the input could not be built"))
        })
}

/// One captured process result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessOutput {
    /// The exit code, or `None` after a signal.
    pub status_code: Option<i32>,
    /// The captured standard output.
    pub stdout: Vec<u8>,
    /// The captured standard error.
    pub stderr: Vec<u8>,
    /// Whether the command wrote more than a stream bound.
    ///
    /// Only a request with [`OutputOverflow::KeepPrefix`] sets it. Each
    /// stream then holds the bytes up to its bound, the last line can be
    /// incomplete, and the exit code is that of a stopped command.
    pub truncated: bool,
}

pub(crate) async fn run_process<T, F>(
    request: RequestHandle,
    process: ProcessRequest,
    map: F,
    process_permit: OwnedSemaphorePermit,
    results: result_queue::ResultSender<T>,
    shutdown: CancellationToken,
) where
    T: Send + 'static,
    F: FnOnce(ProcessOutput) -> T + Send + 'static,
{
    let cancellation = request.cancellation();
    // A handover outlives the shutdown, so it observes its request alone.
    let shutdown = match process.purpose {
        ProcessPurpose::Answer => shutdown,
        ProcessPurpose::Handover => CancellationToken::new(),
    };
    if cancellation.is_cancelled() || shutdown.is_cancelled() {
        drop(process_permit);
        publish(
            &results,
            RuntimeEvent {
                request,
                kind: WorkKind::Process,
                result: Err(RuntimeError::Cancelled),
            },
        );
        return;
    }
    let deadline = process.deadline;
    let result = tokio::select! {
        biased;
        () = shutdown.cancelled() => {
            cancellation.cancel();
            Err(RuntimeError::Cancelled)
        },
        () = cancellation.cancelled() => Err(RuntimeError::Cancelled),
        result = execute_process(process) => result.map(map),
        () = expired(deadline) => Err(RuntimeError::Timeout),
    };
    // Dropping the process future kills the child, because the command sets
    // `kill_on_drop`. The process slot is free before the result is sent, so
    // the caller that reads the result can submit the next command at once.
    drop(process_permit);
    publish(
        &results,
        RuntimeEvent {
            request,
            kind: WorkKind::Process,
            result,
        },
    );
}

async fn execute_process(process: ProcessRequest) -> Result<ProcessOutput, RuntimeError> {
    let input = input_bytes(&process).await?;
    let mut child = spawn(&process)?;
    let stdin = child
        .stdin
        .take()
        .expect("the command configures a piped standard input");
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let capture = OutputCapture {
        overflow: process.output_overflow,
        overflowed: CancellationToken::new(),
    };
    let stdout_bound = (OutputStream::Stdout, process.stdout_bound);
    let stderr_bound = (OutputStream::Stderr, process.stderr_bound);
    // The end of the command ends the work on its streams. A process that the
    // command left behind can hold them open for as long as it lives.
    let exited = CancellationToken::new();
    let write_input = write_input(stdin, &input, &exited);
    let read_output = async {
        // Each stream has its own bound, so a noisy standard error takes no
        // byte from the answer.
        let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let (stdout, stderr) = tokio::try_join!(
            read_bounded(stdout, stdout_bound, &capture, &exited),
            read_bounded(stderr, stderr_bound, &capture, &exited)
        )?;
        Ok((stdout, stderr))
    };
    let wait = async {
        let status = tokio::select! {
            biased;
            status = child.wait() => status,
            () = capture.overflowed.cancelled() => {
                // The kept part is complete, so nothing reads the rest. The
                // command would wait at its full pipe without an end.
                match child.start_kill() {
                    Ok(()) => child.wait().await,
                    Err(error) => Err(error),
                }
            }
        };
        exited.cancel();
        status.map_err(RuntimeError::ProcessRead)
    };
    let (status, (), (stdout, stderr)) = tokio::try_join!(wait, write_input, read_output)?;
    Ok(ProcessOutput {
        status_code: status.code(),
        stdout,
        stderr,
        truncated: capture.overflowed.is_cancelled(),
    })
}

/// Starts the child of one request.
///
/// An answer pipes each stream. A handover closes its output streams.
pub(crate) fn spawn(process: &ProcessRequest) -> Result<Child, RuntimeError> {
    let mut command = Command::new(&process.program);
    let output_stream = || match process.purpose {
        ProcessPurpose::Answer => Stdio::piped(),
        // A background process of the command inherits its streams, so a pipe
        // would stay open for as long as that process lives.
        ProcessPurpose::Handover => Stdio::null(),
    };
    command
        .args(&process.args)
        .stdin(Stdio::piped())
        .stdout(output_stream())
        .stderr(output_stream())
        .kill_on_drop(true);
    if let Some(current_dir) = &process.current_dir {
        command.current_dir(current_dir);
    }
    for name in &process.dropped_variables {
        command.env_remove(name);
    }
    for (name, value) in &process.child_variables {
        command.env(name, value);
    }
    command.spawn().map_err(RuntimeError::ProcessSpawn)
}

/// Writes the input of a command and closes its pipe, or stops when the
/// command ends.
pub(crate) async fn write_input(
    mut stdin: ChildStdin,
    input: &[u8],
    exited: &CancellationToken,
) -> Result<(), RuntimeError> {
    let write = async {
        stdin.write_all(input).await?;
        stdin.shutdown().await
    };
    let written = tokio::select! {
        biased;
        written = write => written,
        () = exited.cancelled() => Ok(()),
    };
    // Only the drop closes the pipe, and a command that reads to the end of
    // its input waits for that.
    drop(stdin);
    match written {
        // The command ended or closed its input before it read all of it. Its
        // exit status and its error text say why, so they are the result.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(RuntimeError::ProcessWrite),
    }
}

/// The overflow rule of the two captured streams of one command.
pub(crate) struct OutputCapture {
    /// The rule for a command that writes more than a stream bound.
    pub(crate) overflow: OutputOverflow,
    /// Set by the stream that reached its bound under
    /// [`OutputOverflow::KeepPrefix`]. It stops the command.
    pub(crate) overflowed: CancellationToken,
}

/// The read buffer for one captured stream.
///
/// Anchor: a buffer size, not a limit (D-022).
const PROCESS_READ_CHUNK_BYTES: usize = 8 * 1024;

/// Reads one stream of a command until the stream ends or the command ends.
///
/// A command that ended wrote each of its bytes before, so the bytes that the
/// pipe holds then are its complete output. The read takes them and stops, as
/// Neovim does. It does not wait for a process that the command left behind
/// and that still holds the pipe open.
pub(crate) async fn read_bounded<R>(
    mut reader: R,
    (stream, bound): (OutputStream, OutputBound),
    capture: &OutputCapture,
    exited: &CancellationToken,
) -> Result<Vec<u8>, RuntimeError>
where
    R: AsyncRead + Unpin + PipeEnd,
{
    let mut output = Vec::new();
    let mut buffer = [0_u8; PROCESS_READ_CHUNK_BYTES];
    loop {
        let read = tokio::select! {
            biased;
            read = reader.read(&mut buffer) => read,
            () = exited.cancelled() => reader.read_present(&mut buffer),
        };
        let count = read.map_err(RuntimeError::ProcessRead)?;
        if count == 0 {
            return Ok(output);
        }
        let admitted = match bound {
            OutputBound::Bytes(limit) => count.min(limit - output.len()),
            OutputBound::Unbounded => count,
        };
        output.extend_from_slice(&buffer[..admitted]);
        if let (OutputBound::Bytes(limit), true) = (bound, admitted < count) {
            debug_assert_eq!(output.len(), limit, "the stream holds its bound");
            return match capture.overflow {
                OutputOverflow::Fail => Err(RuntimeError::OutputLimit { stream, limit }),
                OutputOverflow::KeepPrefix => {
                    capture.overflowed.cancel();
                    Ok(output)
                }
            };
        }
    }
}

/// The read end of one pipe of a command.
pub(crate) trait PipeEnd {
    /// Reads the bytes that the pipe holds now, and never waits.
    ///
    /// `Ok(0)` reports an empty pipe and the end of the stream alike, because
    /// the caller reads no further in both cases.
    fn read_present(&mut self, buffer: &mut [u8]) -> std_io::Result<usize>;
}

#[cfg(unix)]
impl<T: fd::AsFd> PipeEnd for T {
    fn read_present(&mut self, buffer: &mut [u8]) -> std_io::Result<usize> {
        // The runtime opened the pipe without blocking, so an empty pipe
        // answers at once.
        loop {
            match io::read(self.as_fd(), &mut *buffer) {
                Ok(count) => return Ok(count),
                Err(io::Errno::AGAIN) => return Ok(0),
                Err(io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Only Unix gives this read. macOS and Linux are the supported platforms, and
/// another platform keeps the output that it read before the command ended.
#[cfg(not(unix))]
impl<T> PipeEnd for T {
    fn read_present(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}
