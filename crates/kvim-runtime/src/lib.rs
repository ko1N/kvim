//! Background work with cancellation, permits, and publication gates.
//! Adapted from ReviewGraph (MIT), src/runtime.rs.
//!
//! The crate owns the worker service, the external-process service, request
//! identity, and result delivery. It stays generic. It knows nothing about
//! buffers, modes, pickers, or language servers. The caller defines one
//! [`RequestSlot`] for each of those operations.
//!
//! Submission never waits. A submission reserves the worker or process permit
//! in the non-blocking form. When the service is full, submission returns
//! [`SubmitError::Saturated`] and the caller keeps its previous visible state.
//! Every accepted request produces exactly one [`RuntimeEvent`].
//!
//! The result queue has no fixed size (D-022). The permits bound the requests
//! that run, the event loop alone admits work, and each of its owners holds
//! one running request and one waiting request. The queue therefore never
//! holds more results than those owners have requests, and no result is
//! dropped.
//!
//! No request has a deadline unless its caller names one with an anchor
//! (D-023). A newer request, the user, or the shutdown ends the work.
//!
//! See `docs/responsiveness.md` for the binding bounds and the shutdown order.
#![cfg_attr(test, allow(clippy::absolute_paths))]

use rustix::io;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::future;
use std::io as std_io;
use std::io::ErrorKind;
use std::os::fd;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;
use tokio::task;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

mod watch;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod sim_tests;

pub use watch::{
    FileWatcher, WATCH_BATCH_QUEUE_MAX, WATCH_COALESCE_WINDOW, WatchBatch, WatchCoverage,
    WatchError, WatchEvent, WatchEventError, WatchFidelity, WatchKind, is_ignored,
    watch_limit_setting,
};

/// Returns the number of jobs that this machine runs at the same time.
///
/// The value is [`std::thread::available_parallelism`], so the system names
/// it and the rule is equal on each machine (D-022). It is the default count
/// of the worker permits and of the process permits. A system that reports no
/// value gets one job at a time.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{RuntimeLimits, parallelism};
///
/// assert!(parallelism() >= 1);
/// assert_eq!(RuntimeLimits::default().workers(), parallelism());
/// assert_eq!(RuntimeLimits::default().processes(), parallelism());
/// ```
#[must_use]
pub fn parallelism() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

/// The blocking threads that one [`FileWatcher`] uses at the same time.
///
/// The watcher runs its registration and then one scan after the other.
pub const WATCH_BLOCKING_THREADS: usize = 1;

static PROCESS_PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();

/// Returns the process pool that every default runtime shares.
///
/// One editor must not multiply its external-process capacity by constructing a
/// second runtime.
fn process_permits() -> Arc<Semaphore> {
    Arc::clone(PROCESS_PERMITS.get_or_init(|| Arc::new(Semaphore::new(parallelism()))))
}

/// Validated permit counts for one runtime.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{RuntimeLimits, SubmitError};
///
/// let limits = RuntimeLimits::new(2, 1).unwrap();
/// assert_eq!(limits.workers(), 2);
/// assert_eq!(limits.blocking_threads(), 2);
/// assert!(matches!(
///     RuntimeLimits::new(0, 2),
///     Err(SubmitError::InvalidLimits)
/// ));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeLimits {
    workers: usize,
    processes: usize,
}

impl RuntimeLimits {
    /// Creates limits from explicit permit counts.
    ///
    /// The counts have no maximum (D-022). A host that asks for more jobs than
    /// its executor has blocking threads makes the later jobs wait.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::InvalidLimits`] when a count is zero, because a
    /// zero count would reject every request.
    pub const fn new(workers: usize, processes: usize) -> Result<Self, SubmitError> {
        if workers == 0 || processes == 0 {
            return Err(SubmitError::InvalidLimits);
        }
        Ok(Self { workers, processes })
    }

    /// Returns the number of worker jobs that run at the same time.
    #[must_use]
    pub const fn workers(self) -> usize {
        self.workers
    }

    /// Returns the number of processes that run at the same time.
    #[must_use]
    pub const fn processes(self) -> usize {
        self.processes
    }

    /// Returns the blocking threads that the worker jobs of this runtime use.
    ///
    /// Each running worker job holds one blocking thread of the Tokio executor
    /// for one worker permit. The host that builds the executor adds this
    /// value for each runtime, and [`WATCH_BLOCKING_THREADS`] for each
    /// watcher, and states the sum as `max_blocking_threads`. A job that a
    /// caller abandoned keeps its thread and no permit, so a later job can
    /// then wait for a thread.
    #[must_use]
    pub const fn blocking_threads(self) -> usize {
        self.workers
    }
}

impl Default for RuntimeLimits {
    /// Takes [`parallelism`] for the worker permits and the process permits.
    fn default() -> Self {
        let permits = parallelism();
        Self {
            workers: permits,
            processes: permits,
        }
    }
}

/// A monotonically increasing identity for one background request.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RequestId(u64);

impl RequestId {
    /// Returns the underlying value for logs and comparisons.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A stable operation slot whose newest request may publish.
///
/// One slot names one operation, such as the file picker or the active buffer
/// analysis. The caller assigns the concrete slot values.
///
/// # Examples
///
/// ```
/// use kvim_runtime::RequestSlot;
///
/// let picker = RequestSlot::new(1);
/// assert_eq!(picker, RequestSlot::new(1));
/// assert_ne!(picker, RequestSlot::new(2));
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RequestSlot(u32);

impl RequestSlot {
    /// Creates a slot from a stable operation number.
    #[must_use]
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Returns the stable numeric slot value.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Cancellation ownership and identity for one accepted request.
#[derive(Clone, Debug)]
pub struct RequestHandle {
    id: RequestId,
    slot: RequestSlot,
    cancellation: CancellationToken,
    abandoned: CancellationToken,
    /// Set by [`RequestHandle::cancel`] alone, never by the parent token.
    withdrawn: CancellationToken,
}

impl RequestHandle {
    /// Returns the identity of this request.
    #[must_use]
    pub const fn id(&self) -> RequestId {
        self.id
    }

    /// Returns the publication slot of this request.
    #[must_use]
    pub const fn slot(&self) -> RequestSlot {
        self.slot
    }

    /// Returns the cancellation token that the background job observes.
    #[must_use]
    pub fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Cancels this request.
    pub fn cancel(&self) {
        // The mark comes first, so the job sees it with the cancellation.
        self.withdrawn.cancel();
        self.cancellation.cancel();
    }

    /// Cancels this request and gives up the wait for its blocking thread.
    ///
    /// No caller can end a thread that waits inside a system call. The runtime
    /// therefore stops the tracking of that thread and frees its worker slot,
    /// so the thread blocks no later request and no shutdown. An optional job
    /// publishes [`RuntimeError::Cancelled`]. A committing job publishes
    /// nothing, because its outcome is unknown, so only a user who accepts
    /// that reaches this call for it (D-023, D-024).
    pub fn abandon(&self) {
        // The mark comes first, so the job sees it with the cancellation.
        self.abandoned.cancel();
        self.cancel();
    }
}

/// Tracks the newest request in each publication slot.
///
/// The gate never mutates visible state. The event loop asks the gate before it
/// applies a result. [`PublicationGate::begin`] cancels the request that it
/// displaces, so obsolete work stops as early as its job allows.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{PublicationGate, RequestSlot};
/// use tokio_util::sync::CancellationToken;
///
/// let root = CancellationToken::new();
/// let gate = PublicationGate::default();
/// let first = gate.begin(RequestSlot::new(1), &root);
/// let second = gate.begin(RequestSlot::new(1), &root);
///
/// assert!(first.cancellation().is_cancelled());
/// assert!(!gate.accepts(&first));
/// assert!(gate.accepts(&second));
/// ```
#[derive(Debug, Default)]
pub struct PublicationGate {
    next_id: AtomicU64,
    active: Mutex<HashMap<RequestSlot, RequestHandle>>,
}

impl PublicationGate {
    /// Starts one request and cancels the prior request in the same slot.
    pub fn begin(&self, slot: RequestSlot, parent: &CancellationToken) -> RequestHandle {
        let id = self
            .next_id
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .expect("the request counter cannot exhaust in one process")
            + 1;
        let handle = RequestHandle {
            id: RequestId(id),
            slot,
            cancellation: parent.child_token(),
            abandoned: CancellationToken::new(),
            withdrawn: CancellationToken::new(),
        };
        let prior = self.lock_active().insert(slot, handle.clone());
        if let Some(prior) = prior {
            prior.cancel();
        }
        handle
    }

    /// Returns true only while this handle is the newest request in its slot.
    #[must_use]
    pub fn accepts(&self, handle: &RequestHandle) -> bool {
        self.lock_active()
            .get(&handle.slot)
            .is_some_and(|active| active.id == handle.id)
    }

    /// Cancels the newest request in one publication slot.
    pub fn cancel_slot(&self, slot: RequestSlot) {
        if let Some(handle) = self.lock_active().remove(&slot) {
            handle.cancel();
        }
    }

    /// Abandons the newest request in one publication slot.
    ///
    /// [`RequestHandle::abandon`] states the effect.
    pub fn abandon_slot(&self, slot: RequestSlot) {
        if let Some(handle) = self.lock_active().remove(&slot) {
            handle.abandon();
        }
    }

    /// Cancels every tracked request.
    pub fn cancel_all(&self) {
        for handle in self.lock_active().values() {
            handle.cancel();
        }
    }

    fn lock_active(&self) -> MutexGuard<'_, HashMap<RequestSlot, RequestHandle>> {
        self.active
            .lock()
            .expect("the gate mutex guards only local map operations that cannot panic")
    }
}

/// The service that produced one result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkKind {
    /// A processor-bound job on the worker service.
    Worker,
    /// An external command on the process service.
    Process,
}

/// The resource that rejected one submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaturatedResource {
    /// The process service holds no free permit.
    Processes,
    /// The worker service holds no free permit.
    Workers,
}

/// The reason that the runtime refused one submission.
///
/// A refused submission starts no work and produces no [`RuntimeEvent`].
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum SubmitError {
    /// A runtime limit was zero.
    #[error("runtime limits must be nonzero")]
    InvalidLimits,
    /// The runtime rejects new work.
    #[error("runtime is shutting down")]
    ShuttingDown,
    /// One bounded resource is full.
    #[error("runtime resource is saturated: {0:?}")]
    Saturated(SaturatedResource),
}

/// The reason that one accepted request produced no value.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// The request was cancelled, superseded, or stopped by shutdown.
    #[error("request was cancelled")]
    Cancelled,
    /// The request exceeded its deadline.
    #[error("request exceeded its deadline")]
    Timeout,
    /// The worker thread panicked or was aborted.
    #[error("background worker failed")]
    WorkerFailure(#[source] task::JoinError),
    /// The command could not start.
    #[error("failed to spawn process")]
    ProcessSpawn(#[source] std_io::Error),
    /// The runtime could not read the process output.
    #[error("failed to read process output")]
    ProcessRead(#[source] std_io::Error),
    /// The runtime could not write the process input.
    #[error("failed to write process input")]
    ProcessWrite(#[source] std_io::Error),
    /// The process wrote more to one stream than the bound of that stream.
    #[error("process wrote more than {limit} bytes to its {stream}")]
    OutputLimit {
        /// The stream that exceeded its bound.
        stream: OutputStream,
        /// The bound that the request named for that stream.
        limit: usize,
    },
}

/// One guaranteed result for one accepted background request.
#[derive(Debug)]
pub struct RuntimeEvent<T> {
    /// The identity and cancellation owner of the request.
    pub request: RequestHandle,
    /// The service that produced the result.
    pub kind: WorkKind,
    /// The typed value or the typed failure.
    pub result: Result<T, RuntimeError>,
}

/// Receives accepted results on the terminal event loop.
///
/// The receiver stays open while the runtime lives. It returns `None` after the
/// runtime is dropped and every accepted result is delivered.
pub struct EventReceiver<T> {
    receiver: mpsc::UnboundedReceiver<RuntimeEvent<T>>,
    settled: Arc<AtomicU64>,
}

impl<T> EventReceiver<T> {
    /// Waits for the next result.
    pub async fn recv(&mut self) -> Option<RuntimeEvent<T>> {
        let event = self.receiver.recv().await;
        if event.is_some() {
            self.settled.fetch_add(1, Ordering::AcqRel);
        }
        event
    }

    /// Takes one ready result without waiting.
    ///
    /// # Errors
    ///
    /// Returns the queue state when no result is ready.
    pub fn try_recv(&mut self) -> Result<RuntimeEvent<T>, mpsc::error::TryRecvError> {
        let event = self.receiver.try_recv()?;
        self.settled.fetch_add(1, Ordering::AcqRel);
        Ok(event)
    }
}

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
            stdout_bound,
            stderr_bound,
            output_overflow: OutputOverflow::Fail,
            deadline: None,
            purpose: ProcessPurpose::Answer,
        }
    }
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

/// Owns worker jobs, child processes, and result delivery.
///
/// # Examples
///
/// ```
/// use kvim_runtime::{PublicationGate, RequestSlot, Runtime};
///
/// # let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
/// #     .worker_threads(1)
/// #     .enable_all()
/// #     .build()
/// #     .unwrap();
/// tokio_runtime.block_on(async {
///     let (runtime, mut events) = Runtime::new();
///     let gate = PublicationGate::default();
///     let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
///
///     runtime
///         .submit_worker(request, None, |_cancellation| 21 * 2)
///         .unwrap();
///
///     let event = events.recv().await.unwrap();
///     assert_eq!(event.result.unwrap(), 42);
///     runtime.shutdown().await;
/// });
/// ```
pub struct Runtime<T> {
    event_sender: ResultSender<T>,
    worker_permits: Arc<Semaphore>,
    process_permits: Arc<Semaphore>,
    shutdown: CancellationToken,
    shutting_down: AtomicBool,
    tasks: TaskTracker,
}

impl<T> Drop for Runtime<T> {
    /// Rejects new work and cancels owned work, but waits for nothing.
    ///
    /// Normal editor shutdown must call [`Runtime::shutdown`]. This drop is only
    /// the safety net for a panic or an early return.
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        self.tasks.close();
        self.shutdown.cancel();
    }
}

impl<T> Runtime<T>
where
    T: Send + 'static,
{
    /// Reports whether the result of an accepted request waits to be taken.
    ///
    /// A request counts from its acceptance until its receiver took its result,
    /// so the answer stays true while the job runs and while the published
    /// result waits in the queue. It is false when nothing is left to wait for.
    /// Only the receiver ends the count, so no moment shows a published result
    /// as neither running nor waiting.
    #[must_use]
    pub fn has_untaken_results(&self) -> bool {
        self.event_sender.unsettled()
    }

    /// Creates a runtime that shares the one process pool of this program.
    ///
    /// A second default runtime reuses the same process permits, so it adds no
    /// external-process capacity.
    #[must_use]
    pub fn new() -> (Self, EventReceiver<T>) {
        Self::with_resources(RuntimeLimits::default(), process_permits())
    }

    /// Creates an isolated runtime with explicit limits.
    ///
    /// The process permits belong to this runtime alone. Use this constructor
    /// for tests and for embedded runtimes with their own budget.
    #[must_use]
    pub fn with_limits(limits: RuntimeLimits) -> (Self, EventReceiver<T>) {
        let process_permits = Arc::new(Semaphore::new(limits.processes));
        Self::with_resources(limits, process_permits)
    }

    fn with_resources(
        limits: RuntimeLimits,
        process_permits: Arc<Semaphore>,
    ) -> (Self, EventReceiver<T>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let settled = Arc::new(AtomicU64::new(0));
        (
            Self {
                event_sender: ResultSender {
                    sender,
                    accepted: Arc::new(AtomicU64::new(0)),
                    settled: Arc::clone(&settled),
                },
                worker_permits: Arc::new(Semaphore::new(limits.workers)),
                process_permits,
                shutdown: CancellationToken::new(),
                shutting_down: AtomicBool::new(false),
                tasks: TaskTracker::new(),
            },
            EventReceiver { receiver, settled },
        )
    }

    /// Returns the token that cancels every request of this runtime.
    #[must_use]
    pub fn cancellation_root(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Accepts one worker job without waiting for worker capacity.
    ///
    /// A `deadline` of `None` lets the job run until it ends or until a caller
    /// cancels or abandons its request.
    ///
    /// The job receives the cancellation token of the request. A long job must
    /// check that token between its steps.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::ShuttingDown`] after shutdown started, or
    /// [`SubmitError::Saturated`] when the worker service is full.
    pub fn submit_worker<F>(
        &self,
        request: RequestHandle,
        deadline: impl Into<Option<Duration>>,
        job: F,
    ) -> Result<(), SubmitError>
    where
        F: FnOnce(CancellationToken) -> T + Send + 'static,
    {
        self.accept_worker(request, deadline.into(), Commit::Optional, job)
    }

    /// Accepts one worker job that can commit a durable side effect.
    ///
    /// Starting the blocking closure is the commit point. Cancellation and the
    /// deadline can stop the request before that point. After the closure
    /// starts, the runtime waits for its actual result. An arbitrary blocking closure cannot be stopped safely
    /// after it can mutate durable state.
    ///
    /// Shutdown therefore tracks every started job of this kind until it
    /// publishes. See `docs/responsiveness.md`.
    ///
    /// Use [`Runtime::submit_worker`] for every job that changes no durable
    /// state, because a cancellation may drop that job without a loss.
    ///
    /// # Errors
    ///
    /// Returns the saturation and shutdown reasons of
    /// [`Runtime::submit_worker`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::mpsc::channel;
    ///
    /// use kvim_runtime::{PublicationGate, RequestSlot, Runtime};
    ///
    /// # let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
    /// #     .worker_threads(2)
    /// #     .enable_all()
    /// #     .build()
    /// #     .unwrap();
    /// tokio_runtime.block_on(async {
    ///     let (runtime, mut events) = Runtime::new();
    ///     let gate = PublicationGate::default();
    ///     let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    ///     let (entered, started) = channel();
    ///     let (release, released) = channel();
    ///
    ///     runtime
    ///         .submit_committing_worker(request.clone(), None, move |_| {
    ///             entered.send(()).unwrap();
    ///             released.recv().unwrap();
    ///             7
    ///         })
    ///         .unwrap();
    ///
    ///     // The cancellation reaches a job that already changed durable state,
    ///     // so the job still reports the value that it committed.
    ///     started.recv().unwrap();
    ///     request.cancel();
    ///     release.send(()).unwrap();
    ///
    ///     let event = events.recv().await.unwrap();
    ///     assert_eq!(event.result.unwrap(), 7);
    ///     runtime.shutdown().await;
    /// });
    /// ```
    ///
    /// A shutdown never cancels an accepted committing job, also one that did
    /// not start yet (D-023). [`RequestHandle::cancel`], a deadline, and
    /// [`RequestHandle::abandon`] still stop it before it starts. A cancelled
    /// parent token stops it only while the runtime runs, because the runtime
    /// cannot tell that cancellation from its own shutdown. The token of the
    /// closure reports the shutdown.
    pub fn submit_committing_worker<F>(
        &self,
        request: RequestHandle,
        deadline: impl Into<Option<Duration>>,
        job: F,
    ) -> Result<(), SubmitError>
    where
        F: FnOnce(CancellationToken) -> T + Send + 'static,
    {
        self.accept_worker(request, deadline.into(), Commit::Committing, job)
    }

    fn accept_worker<F>(
        &self,
        request: RequestHandle,
        deadline: Option<Duration>,
        commit: Commit,
        job: F,
    ) -> Result<(), SubmitError>
    where
        F: FnOnce(CancellationToken) -> T + Send + 'static,
    {
        self.ensure_running()?;
        let worker_permit = self
            .worker_permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| SubmitError::Saturated(SaturatedResource::Workers))?;
        self.event_sender.accept();
        self.tasks.spawn(run_worker_job(
            request,
            deadline,
            commit,
            job,
            worker_permit,
            self.event_sender.clone(),
            self.shutdown.clone(),
        ));
        Ok(())
    }

    /// Accepts one external command without waiting for process capacity.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::ShuttingDown`] after shutdown started, or
    /// [`SubmitError::Saturated`] when the process service is full.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use kvim_runtime::{OutputBound, ProcessRequest, PublicationGate, RequestSlot, Runtime};
    ///
    /// # let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
    /// #     .worker_threads(1)
    /// #     .enable_all()
    /// #     .build()
    /// #     .unwrap();
    /// tokio_runtime.block_on(async {
    ///     let (runtime, mut events) = Runtime::new();
    ///     let gate = PublicationGate::default();
    ///     let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    ///     // The list is as long as the tree, which the caller already walks.
    ///     let mut process =
    ///         ProcessRequest::new("rg", OutputBound::Unbounded, OutputBound::Bytes(4096));
    ///     process.args = vec!["--files".into()];
    ///
    ///     runtime
    ///         .submit_process(request, process, |output| output.stdout)
    ///         .unwrap();
    ///
    ///     let event = events.recv().await.unwrap();
    ///     assert!(event.result.is_ok());
    ///     runtime.shutdown().await;
    /// });
    /// ```
    pub fn submit_process<F>(
        &self,
        request: RequestHandle,
        process: ProcessRequest,
        map: F,
    ) -> Result<(), SubmitError>
    where
        F: FnOnce(ProcessOutput) -> T + Send + 'static,
    {
        self.ensure_running()?;
        let process_permit = self
            .process_permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| SubmitError::Saturated(SaturatedResource::Processes))?;
        self.event_sender.accept();
        self.tasks.spawn(run_process(
            request,
            process,
            map,
            process_permit,
            self.event_sender.clone(),
            self.shutdown.clone(),
        ));
        Ok(())
    }

    /// Reports whether the worker service has a free slot now.
    ///
    /// A caller that finds no free slot leaves its request queued and waits in
    /// [`Self::worker_available`], so it never submits into a refusal.
    #[must_use]
    pub fn has_free_worker(&self) -> bool {
        self.worker_permits.available_permits() > 0
    }

    /// Waits until the worker service has a free slot.
    ///
    /// A caller whose job got [`SaturatedResource::Workers`] waits here and
    /// then submits again. The wait ends when a job ends, so it needs no
    /// deadline. The slot is not reserved: one owner that submits all work of
    /// this runtime finds it free in its next submission.
    pub async fn worker_available(&self) {
        // The runtime never closes the semaphore, so the wait returns a permit.
        let _permit = self.worker_permits.acquire().await;
    }

    /// Rejects new work, cancels owned work, and waits for cleanup.
    ///
    /// A worker job that commits nothing is cancelled and not awaited, because
    /// its thread can wait in the system for ever (D-023). The wait covers
    /// every process and every committing worker job.
    ///
    /// The operation consumes the runtime, so no caller can submit after it.
    pub async fn shutdown(self) {
        self.begin_shutdown().wait().await;
    }

    /// Rejects new work and cancels owned work, but waits for nothing.
    ///
    /// The operation consumes the runtime, so no caller can submit after it.
    /// The returned value owns the tracked tasks, so a caller that must bound
    /// its wait can observe its own deadline over [`RuntimeDrain::wait`]. A
    /// caller that returns to the wait later loses no task, because the drain
    /// keeps the tracker alive. See `docs/responsiveness.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use kvim_runtime::Runtime;
    ///
    /// # let tokio_runtime = tokio::runtime::Builder::new_current_thread()
    /// #     .enable_all()
    /// #     .build()
    /// #     .unwrap();
    /// tokio_runtime.block_on(async {
    ///     let (runtime, _results) = Runtime::<u8>::new();
    ///     let drain = runtime.begin_shutdown();
    ///     let bounded = tokio::time::timeout(Duration::from_secs(1), drain.wait()).await;
    ///     assert!(bounded.is_ok());
    /// });
    /// ```
    #[must_use = "the tracked tasks must finish before the host stops its runtime"]
    pub fn begin_shutdown(self) -> RuntimeDrain {
        // The tracker shares its state with every clone, so the drain observes
        // the tasks that this runtime spawned.
        let tasks = self.tasks.clone();
        // The drop rejects new work, closes the tracker, and cancels every
        // request of this runtime.
        drop(self);
        RuntimeDrain { tasks }
    }

    fn ensure_running(&self) -> Result<(), SubmitError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(SubmitError::ShuttingDown);
        }
        Ok(())
    }
}

/// Puts the one result of an accepted request into the result queue.
fn publish<T>(results: &ResultSender<T>, event: RuntimeEvent<T>) {
    results.send(event);
}

/// The sending end of the result queue, with the count of requests that it has
/// not settled yet.
///
/// A request settles when its receiver took the result, or when its caller
/// abandoned a committing request that publishes nothing. The count lets a
/// host learn that no accepted request is left to wait for.
struct ResultSender<T> {
    sender: mpsc::UnboundedSender<RuntimeEvent<T>>,
    accepted: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
}

impl<T> Clone for ResultSender<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            accepted: Arc::clone(&self.accepted),
            settled: Arc::clone(&self.settled),
        }
    }
}

impl<T> ResultSender<T> {
    /// Counts one accepted request.
    fn accept(&self) {
        self.accepted.fetch_add(1, Ordering::AcqRel);
    }

    /// Sends one result. The receiver settles the request when it takes it.
    fn send(&self, event: RuntimeEvent<T>) {
        // The send fails only after the receiver is gone. Nothing reads a
        // result then, so the result is dropped with the queue.
        let _closed = self.sender.send(event);
    }

    /// Settles one request that publishes nothing.
    fn forget(&self) {
        self.settled.fetch_add(1, Ordering::AcqRel);
    }

    fn unsettled(&self) -> bool {
        self.settled.load(Ordering::Acquire) < self.accepted.load(Ordering::Acquire)
    }
}

/// The tracked tasks of one runtime that already rejected new work.
///
/// A task that entered its commit masks its cancellation, so the drain is the
/// one owner that can report when every committed side effect finished. See
/// `docs/responsiveness.md`.
#[must_use = "the tracked tasks must finish before the host stops its runtime"]
#[derive(Clone, Debug)]
pub struct RuntimeDrain {
    tasks: TaskTracker,
}

impl RuntimeDrain {
    /// Waits until every tracked task finished.
    ///
    /// The wait borrows the drain, so a caller that bounds it with a deadline
    /// can wait again after the deadline expired.
    pub async fn wait(&self) {
        self.tasks.wait().await;
    }

    /// Reports whether every tracked task already finished.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// Whether one accepted worker job can lose its outcome to a cancellation.
///
/// The distinction is the commit boundary of `docs/embedding.md`: a caller that
/// reserved the mandatory event of a durable side effect must learn the outcome
/// of the job that produces it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Commit {
    /// The job changes no durable state, so a cancellation drops it and the
    /// caller keeps its previous visible state.
    Optional,
    /// The blocking closure can commit a durable side effect. Starting the
    /// closure is its explicit commit point.
    Committing,
}

async fn run_worker_job<T, F>(
    request: RequestHandle,
    deadline: Option<Duration>,
    commit: Commit,
    job: F,
    worker_permit: OwnedSemaphorePermit,
    results: ResultSender<T>,
    shutdown: CancellationToken,
) where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> T + Send + 'static,
{
    let cancellation = request.cancellation();
    // Cancellation and the deadline can stop a job before its blocking closure
    // starts. Starting a committing closure is its explicit commit point,
    // because the runtime cannot identify or stop a later durable mutation
    // inside an arbitrary closure.
    let stopped = match commit {
        Commit::Optional => cancellation.is_cancelled() || shutdown.is_cancelled(),
        // A shutdown never stops an accepted committing job (D-023).
        Commit::Committing => {
            request.withdrawn.is_cancelled()
                || cancellation.is_cancelled() && !shutdown.is_cancelled()
        }
    };
    if stopped {
        // The closure never started, so the worker slot is free before the
        // caller reads the result.
        drop(worker_permit);
        publish(
            &results,
            RuntimeEvent {
                request,
                kind: WorkKind::Worker,
                result: Err(RuntimeError::Cancelled),
            },
        );
        return;
    }
    let worker_cancellation = cancellation.clone();
    let abandoned = request.abandoned.clone();
    let mut worker = task::spawn_blocking(move || job(worker_cancellation));
    let result = match commit {
        Commit::Optional => tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                cancellation.cancel();
                Err(RuntimeError::Cancelled)
            },
            () = cancellation.cancelled() => Err(RuntimeError::Cancelled),
            result = &mut worker => match result {
                // A value that finished after cancellation is obsolete by decision,
                // even though the worker produced it.
                Ok(_) if cancellation.is_cancelled() => Err(RuntimeError::Cancelled),
                Ok(value) => Ok(value),
                Err(source) => Err(RuntimeError::WorkerFailure(source)),
            },
            () = expired(deadline) => {
                cancellation.cancel();
                Err(RuntimeError::Timeout)
            },
        },
        // Starting the closure is the commit point. Aborting a queued blocking
        // task prevents that point. Tokio cannot abort it after it starts, so
        // the join then returns the actual result.
        Commit::Committing => {
            let pre_commit_stop = tokio::select! {
                biased;
                () = stopped_by_caller(&request, &shutdown) => Some(RuntimeError::Cancelled),
                () = expired(deadline) => Some(RuntimeError::Timeout),
                result = &mut worker => {
                    drop(worker_permit);
                    return publish_worker_result(&results, request, result);
                },
            };
            let stop =
                pre_commit_stop.expect("every pre-commit stop branch names its runtime error");
            worker.abort();
            tokio::select! {
                biased;
                // The caller gave up the outcome, so nothing publishes.
                () = abandoned.cancelled() => {
                    results.forget();
                    return;
                }
                result = &mut worker => match result {
                    Ok(value) => Ok(value),
                    Err(source) if source.is_cancelled() => Err(stop),
                    Err(source) => Err(RuntimeError::WorkerFailure(source)),
                },
            }
        }
    };
    // A delivered result frees its capacity: the caller that reads the result
    // can submit the next job at once. The slot of a closure that ended is
    // therefore free before the result is sent. An optional job that still
    // runs holds its worker slot until its thread ends. An abandonment frees
    // the slot at once. A shutdown waits for no job that commits nothing
    // (D-023).
    let held_permit = if worker.is_finished() {
        drop(worker_permit);
        None
    } else {
        Some(worker_permit)
    };
    publish(
        &results,
        RuntimeEvent {
            request,
            kind: WorkKind::Worker,
            result,
        },
    );
    if held_permit.is_some() {
        tokio::select! {
            biased;
            () = abandoned.cancelled() => {}
            () = shutdown.cancelled() => {}
            _ = &mut worker => {}
        }
    }
}

/// Completes when a caller cancels one request.
///
/// The token of a request is a child of its parent token, and the parent of a
/// runtime request is the shutdown token. A shutdown therefore also cancels the
/// token, and this wait does not count that.
async fn stopped_by_caller(request: &RequestHandle, shutdown: &CancellationToken) {
    tokio::select! {
        () = request.withdrawn.cancelled() => return,
        () = request.cancellation.cancelled() => {}
    }
    if shutdown.is_cancelled() {
        request.withdrawn.cancelled().await;
    }
}

/// Completes at the deadline, and never without one.
async fn expired(deadline: Option<Duration>) {
    match deadline {
        Some(deadline) => time::sleep(deadline).await,
        None => future::pending().await,
    }
}

/// Publishes one committing worker that completed before a stop condition.
fn publish_worker_result<T>(
    results: &ResultSender<T>,
    request: RequestHandle,
    result: Result<T, task::JoinError>,
) where
    T: Send + 'static,
{
    publish(
        results,
        RuntimeEvent {
            request,
            kind: WorkKind::Worker,
            result: result.map_err(RuntimeError::WorkerFailure),
        },
    );
}

async fn run_process<T, F>(
    request: RequestHandle,
    process: ProcessRequest,
    map: F,
    process_permit: OwnedSemaphorePermit,
    results: ResultSender<T>,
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
    let mut child = command.spawn().map_err(RuntimeError::ProcessSpawn)?;
    let mut stdin = child
        .stdin
        .take()
        .expect("the command configures a piped standard input");
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let input = process.stdin;
    let capture = OutputCapture {
        overflow: process.output_overflow,
        overflowed: CancellationToken::new(),
    };
    let stdout_bound = (OutputStream::Stdout, process.stdout_bound);
    let stderr_bound = (OutputStream::Stderr, process.stderr_bound);
    // The end of the command ends the work on its streams. A process that the
    // command left behind can hold them open for as long as it lives.
    let exited = CancellationToken::new();
    let write_input = async {
        let write = async {
            stdin.write_all(&input).await?;
            stdin.shutdown().await
        };
        let written = tokio::select! {
            biased;
            written = write => written,
            () = exited.cancelled() => Ok(()),
        };
        // Only the drop closes the pipe, and a command that reads to the end
        // of its input waits for that.
        drop(stdin);
        match written {
            // The command ended or closed its input before it read all of it.
            // Its exit status and its error text say why, so they are the
            // result.
            Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
            other => other.map_err(RuntimeError::ProcessWrite),
        }
    };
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

/// The overflow rule of the two captured streams of one command.
struct OutputCapture {
    /// The rule for a command that writes more than a stream bound.
    overflow: OutputOverflow,
    /// Set by the stream that reached its bound under
    /// [`OutputOverflow::KeepPrefix`]. It stops the command.
    overflowed: CancellationToken,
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
async fn read_bounded<R>(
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
trait PipeEnd {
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
