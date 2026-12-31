//! The terminal-independent editor driver.
//!
//! The driver owns the external services of one editor instance: request
//! identity, result routing, the publication gates, the optional language and
//! watch handles, and the shutdown state. It owns no terminal and no event
//! loop. The host owns both, and the host also owns the visible [`Session`]
//! state that every result reaches. See `docs/embedding.md`.
//!
//! The driver creates no runtime and starts no detached task. The caller
//! supplies one bounded worker and process spawner, and the driver submits
//! every filesystem read, external command, Git read, formatter run, and
//! Tree-sitter parse through it. No entry point of this module performs that
//! work itself, so a host event loop stays free of it. See
//! `docs/responsiveness.md`.
//!
//! [`EditorDriver::shutdown`] consumes the driver, rejects new work, cancels
//! the work that commits nothing, closes the optional services, and observes one
//! deadline. It never cancels a write that the runtime accepted. A
//! deadline that expires while a committed task can still hold a mandatory
//! event returns a must-use [`ShutdownDrain`]. The host keeps its runtime alive
//! until that drain completes.

use std::error;
use std::fmt;
use std::future;
use std::future::Future;
use std::io;
use std::time::Duration;

use thiserror::Error;
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use kvim_language::{
    FormattedDocument, FormatterFailure, FormatterFault, LanguageEvent, LanguageServices, LspError,
};
use kvim_runtime::{
    EventReceiver, FileWatcher, ProcessOutput, ProcessPurpose, PublicationGate, RequestSlot,
    Runtime, RuntimeDrain, RuntimeError, RuntimeEvent, RuntimeLimits, SubmitError, WatchBatch,
    parallelism,
};
use kvim_workspace::{
    FileResult, GitStatusFailure, GitStatusRead, GitUnavailable, PickerResult, PickerSlot,
    WorkspaceResult,
};

use super::clipboard::{command_failure, refused_submission};
use super::embed::EditorInstanceId;
use super::language::{LanguageRequest, dispatch_request};
use super::picker::PickerFailure;
use super::session::{
    AnalysisResult, FileRequestFailure, HELD_INPUTS_MAX, HostProbeFailure, JOB_ANALYSIS,
    JOB_OBSOLETE, JOB_REFUSED, JOB_WALK, MessageLevel, RecoveryLane, RecoverySubmissionFailure,
    Redraw, Session, StoppedWork,
};

/// One completed background operation of one editor instance.
///
/// The value is opaque. A host names it only to build the bounded spawner that
/// [`EditorDriver`] submits its work through, because the spawner is generic
/// over the value that it delivers. See `docs/embedding.md`.
///
/// # Examples
///
/// ```no_run
/// use kvim_runtime::Runtime;
/// use kvim_tui::__private::EditorWork;
///
/// let (spawner, results) = Runtime::<EditorWork>::new();
/// drop((spawner, results));
/// ```
pub struct EditorWork(WorkResult);

impl fmt::Debug for EditorWork {
    /// Names the service that produced the value, and no payload.
    ///
    /// A buffer text, a search result, and a clipboard payload can all hold
    /// user data, so the report names the kind alone.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("EditorWork")
            .field(&self.0.kind())
            .finish()
    }
}

/// One finished unit of background work that the driver observed.
///
/// The value carries the instance that produced it, so a host that drives
/// several editors routes it back to the editor that owns its state.
#[must_use = "a completed unit of work must reach the editor that owns its state"]
pub struct Completed {
    instance: EditorInstanceId,
    outcome: Outcome,
}

impl fmt::Debug for Completed {
    /// Names the instance and the service, and no payload.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Completed")
            .field("instance", &self.instance)
            .field("outcome", &self.outcome.kind())
            .finish()
    }
}

impl Completed {
    /// Returns the editor that owns this work.
    #[inline]
    #[must_use]
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }
}

/// A host routed a driver-owned value to another editor instance.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum DriverError {
    /// The supplied editor does not belong to this driver or completion.
    #[error("editor instance mismatch: expected {expected:?}, received {actual:?}")]
    WrongInstance {
        /// The instance that owns the operation.
        expected: EditorInstanceId,
        /// The instance supplied by the host.
        actual: EditorInstanceId,
    },
}

impl DriverError {
    fn require(expected: EditorInstanceId, actual: EditorInstanceId) -> Result<(), Self> {
        if expected != actual {
            return Err(Self::WrongInstance { expected, actual });
        }
        Ok(())
    }
}

/// A driver rejected an unapplied completion.
pub struct DriverApplyError {
    kind: DriverError,
    completed: Completed,
}

impl DriverApplyError {
    /// Returns the typed routing failure.
    #[must_use]
    pub const fn kind(&self) -> DriverError {
        self.kind
    }

    /// Recovers the unapplied completion for routing to its owner.
    pub fn into_completed(self) -> Completed {
        self.completed
    }
}

impl fmt::Debug for DriverApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DriverApplyError")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for DriverApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(formatter)
    }
}

impl error::Error for DriverApplyError {}

/// What one wait of the driver produced.
enum Outcome {
    /// One request of the bounded spawner finished, or the spawner is gone.
    Work(Box<Option<RuntimeEvent<EditorWork>>>),
    /// One request of the dedicated recovery lane finished.
    Recovery(Box<Option<RuntimeEvent<EditorWork>>>),
    /// The language services published one typed event.
    Language(LanguageEvent),
    /// The workspace watcher published one coalesced burst, or the watch ended.
    Watch(Box<Option<WatchBatch>>),
    /// A worker of the bounded spawner became free while a request waited.
    Worker,
}

impl Outcome {
    /// Returns the service that produced this outcome.
    const fn kind(&self) -> &'static str {
        match self {
            Self::Work(_) => "work",
            Self::Recovery(_) => "recovery",
            Self::Language(_) => "language",
            Self::Watch(_) => "watch",
            Self::Worker => "worker",
        }
    }
}

/// The external services of one embedded editor instance.
///
/// The driver holds the caller-supplied bounded spawner, the result stream of
/// that spawner, the publication gates, and the optional language and watch
/// handles. It performs no filesystem, process, Git, language-server,
/// formatting, or Tree-sitter work of its own: every such job leaves through
/// the spawner as a submitted task. See `docs/responsiveness.md`.
///
/// The host owns the event loop. It calls [`EditorDriver::dispatch`] after each
/// transition, waits on [`EditorDriver::recv`] beside its own events, and hands
/// each finished unit back through [`EditorDriver::apply`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use ratatui::layout::Rect;
///
/// use kvim_runtime::Runtime;
/// use kvim_settings::EditorSettings;
/// use kvim_tui::__private::{EditorDriver, EditorWork, Session};
///
/// # let tokio_runtime = tokio::runtime::Builder::new_current_thread()
/// #     .enable_all()
/// #     .build()
/// #     .expect("the example builds one runtime");
/// # tokio_runtime.block_on(async {
/// let root = std::sync::Arc::new(
///     kvim_path::WorktreeRoot::open(
///         std::env::current_dir().expect("the process holds a working directory"),
///     )
///     .expect("the working directory is a worktree"),
/// );
/// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
///
/// // The host owns the spawner, so the driver creates no runtime of its own.
/// let (spawner, results) = Runtime::<EditorWork>::new();
/// let mut driver = EditorDriver::new(session.instance(), spawner, results);
/// assert_eq!(driver.instance(), session.instance());
///
/// let _redraw = driver
///     .dispatch(&mut session)
///     .expect("the driver owns the session");
/// let drain = driver
///     .shutdown(&mut session, Duration::from_secs(5))
///     .await
///     .expect("the driver owns the session");
/// assert!(drain.is_none(), "every task of this editor finished");
/// # });
/// ```
pub struct EditorDriver {
    instance: EditorInstanceId,
    spawner: Runtime<EditorWork>,
    results: EventReceiver<EditorWork>,
    recovery_spawner: Runtime<EditorWork>,
    recovery_results: EventReceiver<EditorWork>,
    recovery_gate: PublicationGate,
    gate: PublicationGate,
    language: Option<LanguageServices>,
    watcher: Option<FileWatcher>,
    /// Whether the last dispatch left a request queued for want of a free
    /// worker, so [`EditorDriver::recv`] also waits for one.
    awaiting_worker: bool,
}

impl EditorDriver {
    /// Creates the driver of one editor instance.
    ///
    /// The caller owns the spawner, so the driver creates no runtime and starts
    /// no detached task. Capacity is isolated for one instance unless the
    /// caller supplies a spawner that shares an explicit pool.
    #[must_use]
    pub fn new(
        instance: EditorInstanceId,
        spawner: Runtime<EditorWork>,
        results: EventReceiver<EditorWork>,
    ) -> Self {
        let recovery_limits = RuntimeLimits::new(recovery_workers(), RECOVERY_PROCESS_CAPACITY)
            .expect("recovery lane bounds fit runtime limits");
        let (recovery_spawner, recovery_results) = Runtime::with_limits(recovery_limits);
        Self {
            instance,
            spawner,
            results,
            recovery_spawner,
            recovery_results,
            recovery_gate: PublicationGate::default(),
            gate: PublicationGate::default(),
            language: None,
            watcher: None,
            awaiting_worker: false,
        }
    }

    /// Adds the language services of this instance.
    ///
    /// The services are optional. An editor without them stays fully usable,
    /// with no diagnostics, no completion, and no external formatter.
    #[must_use]
    pub fn with_language(mut self, language: LanguageServices) -> Self {
        self.language = Some(language);
        self
    }

    /// Adds the workspace watcher of this instance.
    ///
    /// The watcher is optional. An editor without it stays fully usable, and
    /// the refresh command reads the workspace by hand.
    #[must_use]
    pub fn with_watcher(mut self, watcher: FileWatcher) -> Self {
        self.watcher = Some(watcher);
        self
    }

    /// Returns the editor that this driver serves.
    #[inline]
    #[must_use]
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }

    /// Cancels the active command-completion publication slot.
    pub fn cancel_completion(&self) {
        self.gate.cancel_slot(COMPLETION_SLOT);
    }

    /// Hands every queued request of one host transition to its service.
    ///
    /// The call returns at once. A refused submission reaches the editor as a
    /// typed failure, which names its state on the message line, so the
    /// returned value reports that visible change and the host frame follows
    /// the dispatch as well as the transition before it.
    ///
    /// The call publishes no editor fact. The host reads those facts through
    /// [`Session::take_event`], because the host decides their effect.
    /// # Errors
    ///
    /// Returns [`DriverError::WrongInstance`] before dispatch when `editor`
    /// does not belong to this driver.
    pub fn dispatch(&mut self, editor: &mut Session) -> Result<Redraw, DriverError> {
        DriverError::require(self.instance, editor.instance())?;
        self.awaiting_worker = false;
        Ok(dispatch(
            editor,
            &self.spawner,
            &self.gate,
            &self.recovery_spawner,
            &self.recovery_gate,
            &mut self.language,
            &mut self.awaiting_worker,
        ))
    }

    /// Reports whether a dispatched request has not delivered its result yet.
    ///
    /// The answer is true while a request of the normal lane or the recovery
    /// lane runs, while a published result waits for [`EditorDriver::recv`],
    /// and while a queued request waits for a free worker. The answer is false
    /// when the host can stop waiting after its last [`EditorDriver::dispatch`].
    /// Language server answers and watcher bursts are events of their own and
    /// are not counted.
    #[must_use]
    pub fn has_outstanding_work(&self) -> bool {
        self.awaiting_worker
            || self.spawner.has_running_requests()
            || self.recovery_spawner.has_running_requests()
            || self.results.has_ready()
            || self.recovery_results.has_ready()
    }

    /// Waits for the next finished unit of background work.
    ///
    /// The future performs no work of its own. It installs no terminal, no
    /// signal handler, no panic hook, no tracing subscriber, and no other
    /// process-global owner, so a host can hold one of these futures for every
    /// editor that it runs.
    ///
    /// Every branch of the wait is cancellation safe, so a host may drop the
    /// future inside its own selection and lose no result.
    pub async fn recv(&mut self) -> Completed {
        let outcome = tokio::select! {
            event = self.results.recv() => Outcome::Work(Box::new(event)),
            event = self.recovery_results.recv() => Outcome::Recovery(Box::new(event)),
            event = next_language_event(&mut self.language) => Outcome::Language(event),
            batch = next_watch_batch(&mut self.watcher) => Outcome::Watch(Box::new(batch)),
            () = worker_free(&self.spawner, self.awaiting_worker) => Outcome::Worker,
        };
        Completed {
            instance: self.instance,
            outcome,
        }
    }

    /// Applies one finished unit of work as one editor transition.
    ///
    /// The publication gate rejects an obsolete result before it reaches the
    /// visible state, so a superseded picker, preview, completion, analysis,
    /// formatter, or language-server answer changes nothing.
    ///
    /// `now` is the elapsed time of the host, which the editor stamps on its
    /// log entries and its overlays. The editor reads no clock of its own.
    /// # Errors
    ///
    /// Returns [`DriverApplyError`] with the intact completion before any
    /// mutation when the session or completion belongs to another instance.
    #[allow(clippy::result_large_err)]
    pub fn apply(
        &mut self,
        editor: &mut Session,
        completed: Completed,
        now: Duration,
    ) -> Result<Redraw, DriverApplyError> {
        if let Err(kind) = DriverError::require(self.instance, editor.instance()) {
            return Err(DriverApplyError { kind, completed });
        }
        if let Err(kind) = DriverError::require(self.instance, completed.instance) {
            return Err(DriverApplyError { kind, completed });
        }
        editor.advance_clock(now);
        // A result of a job that `Ctrl-C` gave up must not reach the editor.
        stop_work(editor, &self.gate);
        Ok(match completed.outcome {
            Outcome::Work(event) => complete(editor, &self.gate, *event),
            Outcome::Recovery(event) => complete_recovery(editor, &self.recovery_gate, *event),
            Outcome::Language(event) => publish(editor, event),
            Outcome::Watch(batch) => publish_watch(editor, batch.as_ref().as_ref()),
            // The host dispatches after every applied result, and that
            // dispatch submits the request that waited.
            Outcome::Worker => Redraw::Skipped,
        })
    }

    /// Rejects new work, cancels pre-commit work, and closes every service.
    ///
    /// The operation consumes the driver, so no caller can submit after it. The
    /// watcher stops first, because a stopped watch queues no further directory
    /// read for the services below it.
    ///
    /// The driver cancels every request that has not committed yet. A task that
    /// entered its commit masks that cancellation and stays tracked, so the
    /// wait below covers its mandatory event. The driver aborts no such task.
    ///
    /// A `deadline` of `None` waits for every committing task. The caller then
    /// drops the future when its user will not wait longer (D-023).
    ///
    /// Returns `None` after every tracked task finished and every remaining
    /// result reached `editor`, which leaves the mandatory events in the
    /// bounded outbox of the editor for the host to read.
    ///
    /// Returns [`ShutdownDrain`] when `deadline` expired first. The drain owns
    /// the remaining tasks and their delivery, and the host must keep its
    /// runtime alive until the drain completes.
    /// # Errors
    ///
    /// Returns [`DriverError::WrongInstance`] before shutdown starts when
    /// `editor` does not belong to this driver.
    pub async fn shutdown(
        self,
        editor: &mut Session,
        deadline: impl Into<Option<Duration>>,
    ) -> Result<Option<ShutdownDrain>, DriverError> {
        DriverError::require(self.instance, editor.instance())?;
        let Self {
            instance,
            spawner,
            mut results,
            recovery_spawner,
            mut recovery_results,
            recovery_gate,
            gate,
            language,
            watcher,
            awaiting_worker: _,
        } = self;
        stop_work(editor, &gate);
        let expiry = deadline.into().map(|deadline| Instant::now() + deadline);
        if let Some(watcher) = watcher {
            let _expired = within(expiry, watcher.shutdown()).await;
        }
        if let Some(language) = language {
            let _expired = within(expiry, language.shutdown()).await;
        }
        // A yank right before the exit can still wait for its clipboard write.
        let _ = submit_clipboard_work(editor, &spawner, &gate);
        // The drop of the normal spawner rejects new ordinary work and cancels
        // every request that has not committed yet. A clipboard write is the
        // exception, so the wait below covers it. Recovery remains alive
        // until its ordered active-plus-successor state becomes idle.
        let tasks = spawner.begin_shutdown();
        if within(expiry, tasks.wait()).await.is_none() {
            return Ok(Some(ShutdownDrain {
                instance,
                tasks,
                results,
                gate,
                recovery: RecoveryDrain::Running(recovery_spawner),
                recovery_results,
                recovery_gate,
            }));
        }
        drain_results(editor, &gate, &mut results);
        if within(
            expiry,
            drive_recovery_until_idle(
                editor,
                &recovery_spawner,
                &recovery_gate,
                &mut recovery_results,
            ),
        )
        .await
        .is_none()
        {
            return Ok(Some(ShutdownDrain {
                instance,
                tasks,
                results,
                gate,
                recovery: RecoveryDrain::Running(recovery_spawner),
                recovery_results,
                recovery_gate,
            }));
        }
        let recovery_tasks = recovery_spawner.begin_shutdown();
        if within(expiry, recovery_tasks.wait()).await.is_none() {
            return Ok(Some(ShutdownDrain {
                instance,
                tasks,
                results,
                gate,
                recovery: RecoveryDrain::Draining(recovery_tasks),
                recovery_results,
                recovery_gate,
            }));
        }
        drain_recovery_results(editor, &recovery_gate, &mut recovery_results);
        Ok(None)
    }
}

/// The recovery lane of a shutdown whose deadline expired.
enum RecoveryDrain {
    /// Records can still wait, so the lane accepts their jobs.
    Running(Runtime<EditorWork>),
    /// Every record was handed over, and the lane only ends its jobs.
    Draining(RuntimeDrain),
}

/// Waits for one step of a shutdown, or `None` when the deadline of the caller
/// expired first. Without a deadline, the caller ends the wait itself.
async fn within<F: Future>(expiry: Option<Instant>, step: F) -> Option<F::Output> {
    match expiry {
        Some(expiry) => timeout_at(expiry, step).await.ok(),
        None => Some(step.await),
    }
}

/// The tracked work of one driver whose shutdown deadline expired.
///
/// The drain owns every task that can still commit a side effect, the result
/// stream of those tasks, and the publication gates that admit their answers.
/// The host must keep its asynchronous runtime alive until
/// [`ShutdownDrain::complete`] returns. See `docs/embedding.md`.
#[must_use = "the drain owns the mandatory events of every committed side effect"]
pub struct ShutdownDrain {
    instance: EditorInstanceId,
    tasks: RuntimeDrain,
    results: EventReceiver<EditorWork>,
    gate: PublicationGate,
    recovery: RecoveryDrain,
    recovery_results: EventReceiver<EditorWork>,
    recovery_gate: PublicationGate,
}

impl ShutdownDrain {
    /// Returns the editor that owns the remaining events.
    #[inline]
    #[must_use]
    pub const fn instance(&self) -> EditorInstanceId {
        self.instance
    }

    /// Waits for every tracked task and publishes every mandatory event.
    ///
    /// The wait is bounded by the deadlines of the submitted work alone, so it
    /// returns without a further deadline of its own. Every remaining result
    /// then reaches `editor`, which commits the reserved slot of each completed
    /// write and each completed workspace mutation.
    /// # Errors
    ///
    /// Returns [`DriverError::WrongInstance`] before waiting or draining when
    /// `editor` does not belong to this drain.
    pub async fn complete(mut self, editor: &mut Session) -> Result<Redraw, DriverError> {
        DriverError::require(self.instance, editor.instance())?;
        self.tasks.wait().await;
        let redraw = drain_results(editor, &self.gate, &mut self.results);
        match self.recovery {
            RecoveryDrain::Running(spawner) => {
                drive_recovery_until_idle(
                    editor,
                    &spawner,
                    &self.recovery_gate,
                    &mut self.recovery_results,
                )
                .await;
                spawner.begin_shutdown().wait().await;
            }
            RecoveryDrain::Draining(tasks) => tasks.wait().await,
        }
        Ok(redraw.or(drain_recovery_results(
            editor,
            &self.recovery_gate,
            &mut self.recovery_results,
        )))
    }
}

/// Writes every recovery record that waits, and returns when none is left.
///
/// Each wait of this loop ends through an event of the recovery lane: a result
/// that arrives, or a worker that becomes free. A refused submission therefore
/// never repeats without a wait, and the loop needs no bound on its attempts.
/// It ends when no lane holds a step that waits or runs. A step that failed
/// stays paused in its lane, so it does not keep the loop alive.
async fn drive_recovery_until_idle(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    results: &mut EventReceiver<EditorWork>,
) {
    loop {
        // Each accepted step leaves the queue, and the first refusal ends the
        // pass, so the pass ends after at most one step for each lane.
        let mut refused = None;
        while refused.is_none() && editor.has_queued_recovery_work() {
            refused = match hand_over_recovery(editor, spawner, gate).1 {
                RecoveryHandover::Accepted => None,
                RecoveryHandover::Refused(resource) => Some(resource),
            };
        }
        let event = match refused {
            None if !editor.has_submitted_recovery_work() => break,
            // Only the end of a job frees a worker. The result of that job can
            // belong to an older request, so the free worker ends the wait too.
            Some(RecoveryRefusal::Workers) => tokio::select! {
                biased;
                event = results.recv() => event,
                () = spawner.worker_available() => continue,
            },
            None => results.recv().await,
            // The lane ended, so no later submission can succeed.
            Some(RecoveryRefusal::Ended) => break,
        };
        let Some(event) = event else {
            break;
        };
        let _ = complete_recovery(editor, gate, Some(event));
    }
}

/// Applies every ready result of one ended spawner.
///
/// Every tracked task already finished, so the stream holds every result that a
/// committed side effect produced and no further result can arrive.
fn drain_results(
    editor: &mut Session,
    gate: &PublicationGate,
    results: &mut EventReceiver<EditorWork>,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    while let Ok(event) = results.try_recv() {
        redraw = redraw.or(complete(editor, gate, Some(event)));
    }
    debug_assert!(
        results.try_recv().is_err(),
        "every tracked task finished, so no further result can arrive"
    );
    redraw
}

fn drain_recovery_results(
    editor: &mut Session,
    gate: &PublicationGate,
    results: &mut EventReceiver<EditorWork>,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    while let Ok(event) = results.try_recv() {
        redraw = redraw.or(complete_recovery(editor, gate, Some(event)));
    }
    debug_assert!(
        results.try_recv().is_err(),
        "every recovery task finished, so no further result can arrive"
    );
    redraw
}

/// The largest number of recovery writes that run at the same time.
fn recovery_workers() -> usize {
    parallelism()
}

/// The process capacity of the recovery lane, which submits no processes.
///
/// Anchor: slot count (D-022).
const RECOVERY_PROCESS_CAPACITY: usize = 1;

/// The publication slot of every file operation.
///
/// The editor runs one file operation at a time, so one slot holds every open
/// and every save. A newer request cancels the older request in this slot.
const FILE_SLOT: RequestSlot = RequestSlot::new(1);

/// The publication slot of every buffer analysis.
///
/// One slot holds the analysis of the active buffer, so a newer buffer version
/// cancels the parse of the version that it replaced.
const ANALYSIS_SLOT: RequestSlot = RequestSlot::new(2);

/// The publication slot of every workspace operation.
///
/// The file tree runs one directory read or one mutation at a time, so one slot
/// holds every workspace operation.
const WORKSPACE_SLOT: RequestSlot = RequestSlot::new(3);

/// The publication slot of the candidates of the open picker.
///
/// A newer query cancels the search that it replaces, so the obsolete `rg`
/// process stops and its result never reaches the screen.
const PICKER_SLOT: RequestSlot = RequestSlot::new(4);

/// The publication slot of the preview of the open picker.
///
/// A newer selection cancels the preview that it replaces.
const PREVIEW_SLOT: RequestSlot = RequestSlot::new(5);

/// The publication slot of every system clipboard command.
///
/// The session runs one clipboard operation at a time, so one slot holds every
/// write and every read. A newer operation cancels the command that it
/// replaces. See `docs/clipboard.md`.
const CLIPBOARD_SLOT: RequestSlot = RequestSlot::new(6);

/// The publication slot of the Git status of the workspace.
///
/// The file tree runs one status read at a time. A newer trigger waits for the
/// read that runs and starts its own read after it. See `docs/git.md`.
const GIT_SLOT: RequestSlot = RequestSlot::new(7);

/// The publication slot of the external formatter of one buffer.
///
/// A save waits for its formatter answer, and the session starts no second
/// format while one runs, so one slot holds every formatter run. See
/// `docs/language-services.md`.
const FORMAT_SLOT: RequestSlot = RequestSlot::new(8);

/// The publication slot of the workspace walk of the command-line completion.
///
/// One open command line asks for one walk, so a newer command line cancels the
/// walk of the line that it replaces and the gate rejects the obsolete result.
/// See `docs/files.md`.
const COMPLETION_SLOT: RequestSlot = RequestSlot::new(9);

/// The publication slot of the host probe of the `:diagnostics` command.
///
/// One command starts one probe, and the session starts no second probe while
/// one runs, so one slot holds every host report. See `docs/architecture.md`.
const DIAGNOSTICS_SLOT: RequestSlot = RequestSlot::new(10);

/// The kind of work that owns one publication slot of the main lane.
///
/// A failure names no result, so its slot alone decides which owner takes it.
/// The match over this set is exhaustive: a new slot needs its own route, and no
/// failure of another slot can end the pending file operation.
#[derive(Clone, Copy, Debug)]
enum SlotOwner {
    File,
    Analysis,
    Workspace,
    Picker(PickerSlot),
    Clipboard,
    Git,
    Format,
    Completion,
    HostReport,
}

impl SlotOwner {
    /// Returns the owner of one slot, or `None` for a slot without a route.
    const fn of(slot: RequestSlot) -> Option<Self> {
        match slot {
            FILE_SLOT => Some(Self::File),
            ANALYSIS_SLOT => Some(Self::Analysis),
            WORKSPACE_SLOT => Some(Self::Workspace),
            PICKER_SLOT => Some(Self::Picker(PickerSlot::Candidates)),
            PREVIEW_SLOT => Some(Self::Picker(PickerSlot::Preview)),
            CLIPBOARD_SLOT => Some(Self::Clipboard),
            GIT_SLOT => Some(Self::Git),
            FORMAT_SLOT => Some(Self::Format),
            COMPLETION_SLOT => Some(Self::Completion),
            DIAGNOSTICS_SLOT => Some(Self::HostReport),
            _ => None,
        }
    }
}

/// The picker requests that one loop iteration submits.
///
/// One transition produces at most one candidate request and one preview
/// request, so the bound covers every request that it can produce.
///
/// Anchor: slot count (D-022).
const PICKER_DISPATCH_MAX: usize = 2;

/// The workspace requests that one loop iteration submits.
///
/// The file tree runs one workspace operation at a time, so one transition
/// produces at most one directory read or one mutation. The bound keeps the
/// submission loop finite even if a later change let the tree offer the same
/// read again, so a defect of that shape can never hang the event loop. See
/// `docs/responsiveness.md`.
///
/// Anchor: slot count (D-022).
const WORKSPACE_DISPATCH_MAX: usize = 1;

/// The submission passes that one loop iteration runs.
///
/// One pass can queue the work of another owner: a formatting request that no
/// language server accepts completes the save that waited for it, and that save
/// must reach the worker service inside the same iteration. A single pass would
/// leave the save in its outbox until the next terminal event, so the write and
/// its report would follow the next key instead of the command. Two passes
/// cover that chain, because the second pass only reports a refusal on the
/// message line and queues no further work. The bound keeps the pass finite, so
/// a request that its service offers again can never hold the loop. See
/// `docs/responsiveness.md`.
const DISPATCH_PASSES_MAX: usize = 2;

/// One completed background operation of the editor.
///
/// The runtime is generic over its result, and the editor submits both file work
/// and language work, so one value names both.
enum WorkResult {
    /// One file operation finished.
    File(FileResult),
    /// One durable crash-recovery checkpoint finished.
    Recovery(super::session::RecoveryCheckpointResult),
    /// One buffer analysis finished.
    Analysis(AnalysisResult),
    /// One workspace operation of the file tree finished.
    Workspace(WorkspaceResult),
    /// One picker operation finished.
    Picker(PickerResult),
    /// The workspace walk of the command-line completion finished.
    Completion(PickerResult),
    /// One system clipboard command finished.
    Clipboard(ProcessOutput),
    /// One Git status read of the workspace finished.
    Git(Result<GitStatusRead, GitStatusFailure>),
    /// One run of the external formatter of one buffer finished.
    Format(Result<Option<FormattedDocument>, FormatterFailure>),
    /// One host probe finished and produced the report as plain text.
    HostReport(String),
}

impl WorkResult {
    /// Returns the service that produced this result.
    const fn kind(&self) -> &'static str {
        match self {
            Self::Recovery(_) => "recovery checkpoint",
            Self::File(_) => "file",
            Self::Analysis(_) => "analysis",
            Self::Workspace(_) => "workspace",
            Self::Picker(_) => "picker",
            Self::Completion(_) => "completion",
            Self::Clipboard(_) => "clipboard",
            Self::Git(_) => "git",
            Self::Format(_) => "format",
            Self::HostReport(_) => "host report",
        }
    }
}

/// Waits for the next result of the language services.
///
/// The future never completes while the editor runs without language services,
/// so the loop then waits for a terminal event alone.
async fn next_language_event(language: &mut Option<LanguageServices>) -> LanguageEvent {
    match language {
        Some(language) => match language.recv().await {
            Some(event) => event,
            // The services hold their own sender, so the queue never closes.
            None => future::pending().await,
        },
        None => future::pending().await,
    }
}

/// Waits for the next coalesced burst of the workspace watcher.
///
/// The future never completes while the editor runs without a watcher, so the
/// loop then waits for its other events alone.
///
/// Returns `None` once when the watch ended, which happens when the platform
/// refused the deferred registration. The call drops the ended watcher, so the
/// loop reports that state once and then waits for its other events alone.
async fn next_watch_batch(watcher: &mut Option<FileWatcher>) -> Option<WatchBatch> {
    let Some(active) = watcher else {
        return future::pending().await;
    };
    match active.recv().await {
        Some(batch) => Some(batch),
        None => {
            // The coalescing task ended, so no further burst can arrive. It
            // dropped the platform watcher before it closed this stream, so no
            // callback thread outlives this value.
            *watcher = None;
            None
        }
    }
}

/// Applies one coalesced burst of workspace filesystem changes.
///
/// A burst that never arrived reports that no watcher observes the workspace,
/// because the deferred registration failed. The editor stays fully usable and
/// the refresh command reads the workspace by hand. See `docs/files.md`.
fn publish_watch(editor: &mut Session, batch: Option<&WatchBatch>) -> Redraw {
    match batch {
        Some(batch) => editor.apply_watch_batch(batch),
        None => editor.report_watch_unavailable(),
    }
}

/// Applies one typed result of the language services.
///
/// The loop reports the elapsed time first, because a progress report and a
/// message both need it and neither carries a time of its own.
fn publish(editor: &mut Session, event: LanguageEvent) -> Redraw {
    editor.apply_language_event(event)
}

/// Hands the queued language requests to the language services.
///
/// Every call returns at once. The services own the process, the deadlines, and
/// the protocol bounds, so the loop never reads, writes, or waits for a server.
///
/// A refused request reaches the session as a typed failure, which reports the
/// state on the message line and completes a save that waited for a formatter.
/// The returned value carries that visible change to the caller, so the frame
/// follows the dispatch and not the next key.
///
/// A running session that refuses a request holds a copy of every document that
/// it opened, so the session opens the refused document again. The pass then
/// ends, because that session refuses every further request of the same pass.
/// See `docs/language-services.md`.
fn submit_language_work(
    editor: &mut Session,
    mut language: Option<&mut LanguageServices>,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    // The outbox has no fixed size (D-022): the loop sends every request that
    // the session holds and ends when the outbox is empty.
    while let Some(request) = editor.take_language_request() {
        let result = match (language.as_deref_mut(), &request) {
            (Some(language), LanguageRequest::Start { path }) => {
                language.revive(path);
                Ok(Vec::new())
            }
            (Some(language), _) => {
                let route = editor.language_route(request.path());
                dispatch_request(route, &request, |path| language.sessions(path))
            }
            // A workspace root that the services refused leaves the editor
            // usable with no language service at all.
            (None, _) => Err(LspError::NoServerDeclared),
        };
        redraw = redraw.or(editor.apply_language_dispatch(&request, result));
    }
    redraw
}

/// Hands every queued request of one iteration to the service that runs it.
///
/// A pass can queue the work of another owner, so the dispatch repeats inside
/// [`DISPATCH_PASSES_MAX`]. The returned value reports every visible change that
/// a refused submission produced, because a refusal names its state on the
/// message line and the frame must follow that report.
fn dispatch(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    recovery_spawner: &Runtime<EditorWork>,
    recovery_gate: &PublicationGate,
    language: &mut Option<LanguageServices>,
    awaiting_worker: &mut bool,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    // Each held input runs over drained outboxes, exactly as a typed one does.
    // No input arrives during this loop, so the queue only shrinks.
    for _ in 0..=HELD_INPUTS_MAX {
        stop_work(editor, gate);
        redraw = redraw.or(submit_recovery_work(
            editor,
            recovery_spawner,
            recovery_gate,
        ));
        for _ in 0..DISPATCH_PASSES_MAX {
            redraw = redraw.or(submit_background_work(
                editor,
                spawner,
                gate,
                awaiting_worker,
            ));
            redraw = redraw.or(submit_language_work(editor, language.as_mut()));
        }
        if !editor.run_held_input() {
            break;
        }
        redraw = Redraw::Needed;
    }
    // Held input and service results can free the keys or move the focus.
    redraw
        .or(editor.reconcile_recovery_question())
        .or(editor.refresh_wait())
}

/// Waits for a free worker of the spawner while a request waits for one.
///
/// Without a waiting request the future never completes. The wait ends when a
/// job ends, so it needs no deadline and the driver never retries without it.
async fn worker_free(spawner: &Runtime<EditorWork>, waiting: bool) {
    if waiting {
        spawner.worker_available().await;
    } else {
        future::pending::<()>().await;
    }
}

/// Gives up the background jobs that `Ctrl-C` stopped.
///
/// This runs before every new submission and before every result, so a stopped
/// job never reaches the request that replaced it.
fn stop_work(editor: &mut Session, gate: &PublicationGate) {
    for work in editor.take_stopped_work() {
        match work {
            // The thread of a file operation may wait in the system for ever.
            StoppedWork::File => gate.abandon_slot(FILE_SLOT),
            // The cancellation ends the program.
            StoppedWork::Format => gate.cancel_slot(FORMAT_SLOT),
            StoppedWork::Clipboard => gate.cancel_slot(CLIPBOARD_SLOT),
            StoppedWork::HostProbe => gate.cancel_slot(DIAGNOSTICS_SLOT),
        }
    }
}

/// Hands the queued file and analysis jobs to the bounded worker service.
///
/// A refused submission reaches the session as a typed failure, so the editor
/// keeps its previous visible state and reports the refusal.
fn submit_background_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    awaiting_worker: &mut bool,
) -> Redraw {
    submit_file_work(editor, spawner, gate, awaiting_worker)
        .or(submit_analysis_work(editor, spawner, gate))
        .or(submit_workspace_work(editor, spawner, gate))
        .or(submit_picker_work(editor, spawner, gate))
        .or(submit_completion_work(
            editor,
            spawner,
            gate,
            awaiting_worker,
        ))
        .or(submit_clipboard_work(editor, spawner, gate))
        .or(submit_git_work(editor, spawner, gate))
        .or(submit_format_work(editor, spawner, gate))
        .or(submit_host_work(editor, spawner, gate))
}

/// Hands the queued formatter run to the bounded process service.
///
/// The program reads the buffer and writes the formatted document, so it never
/// runs on this loop. A refused submission returns to the session as a typed
/// failure, which saves the unformatted content. See
/// `docs/language-services.md`.
fn submit_format_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(request) = editor.take_format_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(FORMAT_SLOT, &spawner.cancellation_root());
    let command = request.command();
    let submitted = spawner.submit_process(handle, command, move |output| {
        EditorWork(WorkResult::Format(request.publish(&output)))
    });
    if submitted.is_err() {
        return editor
            .apply_format_result(Err(FormatterFailure::Failed(FormatterFault::Submission)));
    }
    Redraw::Skipped
}

/// Hands the queued Git status read to the bounded process service.
///
/// The command reads the repository, so it never runs on this loop. A refused
/// submission returns to the session as a typed failure, which keeps the marks
/// of the last successful read. See `docs/git.md`.
fn submit_git_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(request) = editor.take_git_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(GIT_SLOT, &spawner.cancellation_root());
    let command = request.command();
    let submitted = spawner.submit_process(handle, command, move |output| {
        EditorWork(WorkResult::Git(request.publish(&output)))
    });
    if submitted.is_err() {
        return editor.apply_git_result(Err(GitStatusFailure::Unavailable(
            GitUnavailable::Submission,
        )));
    }
    Redraw::Skipped
}

/// Returns the typed Git failure of one runtime failure.
///
/// A command that cannot start is a normal state: the editor names it once and
/// stays usable without the repository state.
fn git_failure(error: &RuntimeError) -> GitStatusFailure {
    match error {
        RuntimeError::ProcessSpawn(source) if source.kind() == io::ErrorKind::NotFound => {
            GitStatusFailure::CommandMissing
        }
        RuntimeError::ProcessSpawn(_) => GitStatusFailure::Unavailable(GitUnavailable::Spawn),
        RuntimeError::Cancelled => GitStatusFailure::Unavailable(GitUnavailable::Cancelled),
        RuntimeError::Timeout => GitStatusFailure::Unavailable(GitUnavailable::Timeout),
        RuntimeError::WorkerFailure(_) => GitStatusFailure::Unavailable(GitUnavailable::Worker),
        RuntimeError::ProcessRead(_) | RuntimeError::ProcessWrite(_) => {
            GitStatusFailure::Unavailable(GitUnavailable::ProcessIo)
        }
        RuntimeError::OutputLimit { .. } => {
            GitStatusFailure::Unavailable(GitUnavailable::OutputLimit)
        }
    }
}

/// Hands the queued clipboard command to the bounded process service.
///
/// The command reaches the system clipboard, so it never runs on this loop. A
/// refused submission returns to the session as a typed failure, which keeps
/// the unnamed register and lets a deferred paste fall back to it. See
/// `docs/clipboard.md`.
fn submit_clipboard_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(command) = editor.take_clipboard_request() else {
        return Redraw::Skipped;
    };
    // A write hands the text to the system, so the shutdown must not cancel it.
    // A newer clipboard command in the same slot still replaces it.
    let parent = match command.purpose {
        ProcessPurpose::Handover => CancellationToken::new(),
        ProcessPurpose::Answer => spawner.cancellation_root(),
    };
    let handle = gate.begin(CLIPBOARD_SLOT, &parent);
    let submitted = spawner.submit_process(handle, command, |output| {
        EditorWork(WorkResult::Clipboard(output))
    });
    if let Err(error) = submitted {
        return editor.apply_clipboard_result(Err(refused_submission(error)));
    }
    Redraw::Skipped
}

/// Hands the queued picker work to the bounded worker and process services.
///
/// A workspace walk and a preview read are worker jobs. A ripgrep search is an
/// external command, so it reaches the process service instead. Both slots
/// cancel the request that a newer one replaces.
fn submit_picker_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    for _ in 0..PICKER_DISPATCH_MAX {
        let Some(request) = editor.take_picker_request() else {
            return redraw;
        };
        let slot = request.slot();
        let handle = gate.begin(publication_slot(slot), &spawner.cancellation_root());
        let submitted = match request.command() {
            Some(command) => spawner.submit_process(handle, command, move |output| {
                EditorWork(WorkResult::Picker(request.publish(&output)))
            }),
            None => spawner.submit_worker(handle, None, move |cancellation| {
                EditorWork(WorkResult::Picker(request.run(&cancellation)))
            }),
        };
        if let Err(error) = submitted {
            redraw = redraw.or(editor.abandon_picker_request(
                slot,
                match error {
                    SubmitError::Saturated(_) => PickerFailure::Saturated,
                    SubmitError::InvalidLimits | SubmitError::ShuttingDown => {
                        PickerFailure::Cancelled
                    }
                },
            ));
        }
    }
    debug_assert!(
        editor.take_picker_request().is_none(),
        "one transition produces fewer picker requests than the dispatch bound"
    );
    redraw
}

/// Hands the workspace walk of the command-line completion to the worker.
///
/// The walk is the same job that the file picker submits, so one walk serves
/// both. The command line reads no directory and waits for no result, so a
/// refused submission leaves it without a path list and reports nothing. See
/// `docs/files.md`.
fn submit_completion_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    awaiting_worker: &mut bool,
) -> Redraw {
    // The walk of a completion waits for a free worker, as a file request does.
    if !spawner.has_free_worker() {
        *awaiting_worker = true;
        return Redraw::Skipped;
    }
    let Some(request) = editor.take_completion_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(COMPLETION_SLOT, &spawner.cancellation_root());
    // A refusal leaves the completion in the state that it already holds, so
    // the editor has nothing to clear and nothing to report.
    let _refused = spawner.submit_worker(handle, None, move |cancellation| {
        EditorWork(WorkResult::Completion(request.run(&cancellation)))
    });
    Redraw::Skipped
}

/// Hands the queued host probe to the bounded worker service.
///
/// The probe reads the executable search path once for each declared program,
/// so it never runs on this loop. A refused submission reaches the session as a
/// typed failure, because the user asked for the report and must learn that it
/// failed. See `docs/architecture.md`.
fn submit_host_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(request) = editor.take_host_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(DIAGNOSTICS_SLOT, &spawner.cancellation_root());
    let submitted = spawner.submit_worker(handle, None, move |_cancellation| {
        EditorWork(WorkResult::HostReport(request.run()))
    });
    if let Err(error) = submitted {
        return editor.abandon_host_request(match error {
            SubmitError::Saturated(_) => HostProbeFailure::Saturated,
            SubmitError::InvalidLimits | SubmitError::ShuttingDown => HostProbeFailure::Cancelled,
        });
    }
    Redraw::Skipped
}

/// Returns the typed host-probe failure of one runtime failure.
const fn host_failure(error: &RuntimeError) -> HostProbeFailure {
    match error {
        RuntimeError::Timeout => HostProbeFailure::Timeout,
        RuntimeError::Cancelled
        | RuntimeError::WorkerFailure(_)
        | RuntimeError::ProcessSpawn(_)
        | RuntimeError::ProcessRead(_)
        | RuntimeError::ProcessWrite(_)
        | RuntimeError::OutputLimit { .. } => HostProbeFailure::Cancelled,
    }
}

/// Returns the publication slot of one picker operation.
const fn publication_slot(slot: PickerSlot) -> RequestSlot {
    match slot {
        PickerSlot::Candidates => PICKER_SLOT,
        PickerSlot::Preview => PREVIEW_SLOT,
    }
}

/// Returns the typed picker failure of one runtime failure.
///
/// A command that cannot start is a normal state: the editor reports it and
/// stays usable without the search picker.
const fn picker_failure(error: &RuntimeError) -> PickerFailure {
    match error {
        RuntimeError::Timeout => PickerFailure::Timeout,
        RuntimeError::ProcessSpawn(_) => PickerFailure::CommandMissing,
        RuntimeError::Cancelled
        | RuntimeError::WorkerFailure(_)
        | RuntimeError::ProcessRead(_)
        | RuntimeError::ProcessWrite(_)
        | RuntimeError::OutputLimit { .. } => PickerFailure::Cancelled,
    }
}

/// Hands the queued directory read or mutation to the bounded worker service.
///
/// A refused submission reaches the session as a typed failure, so the file
/// tree keeps the state that it held before the request.
fn submit_workspace_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    for _ in 0..WORKSPACE_DISPATCH_MAX {
        let Some(request) = editor.take_workspace_request() else {
            return redraw;
        };
        let handle = gate.begin(WORKSPACE_SLOT, &spawner.cancellation_root());
        // A mutation owns a reserved outbox slot. Starting its blocking closure
        // is the commit point, so the runtime always reports its actual result
        // after that point. A directory read changes nothing durable, so a
        // newer read may cancel it. See `docs/responsiveness.md`.
        let commits = request.commits();
        let job =
            |_cancellation: CancellationToken| EditorWork(WorkResult::Workspace(request.run()));
        let submitted = if commits {
            spawner.submit_committing_worker(handle, None, job)
        } else {
            spawner.submit_worker(handle, None, job)
        };
        // A refused submission clears the pending state of the tree, so the
        // next transition offers the read again instead of waiting for a result
        // that never arrives.
        if let Err(error) = submitted {
            redraw = redraw.or(editor.abandon_workspace_request(match error {
                SubmitError::Saturated(_) => FileRequestFailure::Saturated,
                SubmitError::InvalidLimits | SubmitError::ShuttingDown => {
                    FileRequestFailure::Cancelled
                }
            }));
        }
    }
    redraw
}

/// Hands one recovery checkpoint to a committing worker without blocking other work.
fn submit_recovery_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    hand_over_recovery(editor, spawner, gate).0
}

/// Why the recovery lane took no step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryRefusal {
    /// Every worker runs a job.
    Workers,
    /// The lane accepts no further work.
    Ended,
}

/// The outcome of one handover to the recovery lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryHandover {
    /// The lane runs the step, or no step waited.
    Accepted,
    /// The lane took no step. A step that can run later waits in its lane again.
    Refused(RecoveryRefusal),
}

fn hand_over_recovery(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> (Redraw, RecoveryHandover) {
    let Some(checkpoint) = editor.take_recovery_checkpoint() else {
        return (Redraw::Skipped, RecoveryHandover::Accepted);
    };
    let slot = RequestSlot::new(checkpoint.lane().slot());
    let handle = gate.begin(slot, &spawner.cancellation_root());
    let job_checkpoint = checkpoint.clone();
    let submitted = spawner.submit_committing_worker(handle, None, move |_| {
        EditorWork(WorkResult::Recovery(job_checkpoint.run()))
    });
    let Err(error) = submitted else {
        return (Redraw::Skipped, RecoveryHandover::Accepted);
    };
    let (failure, refusal) = match error {
        // The lane submits no process, so its other bound is the workers.
        SubmitError::Saturated(_) => (
            RecoverySubmissionFailure::Saturated,
            RecoveryRefusal::Workers,
        ),
        SubmitError::InvalidLimits | SubmitError::ShuttingDown => {
            (RecoverySubmissionFailure::Cancelled, RecoveryRefusal::Ended)
        }
    };
    (
        editor.refuse_recovery_checkpoint(checkpoint, failure),
        RecoveryHandover::Refused(refusal),
    )
}

/// Hands the queued file request to the bounded worker service.
fn submit_file_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    awaiting_worker: &mut bool,
) -> Redraw {
    // A request that finds every worker busy stays queued. The driver then
    // waits for a free worker and submits it after that wait, so a host that
    // waits for the open or the save never waits with nothing queued.
    if !spawner.has_free_worker() {
        *awaiting_worker = true;
        return Redraw::Skipped;
    }
    let Some(request) = editor.take_file_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(FILE_SLOT, &spawner.cancellation_root());
    // A save owns a reserved outbox slot. Starting its blocking closure is the
    // commit point, so the runtime always reports its actual result after that
    // point. An open and a reload change nothing durable, so a newer request may
    // cancel them. See `docs/responsiveness.md`.
    let commits = request.commits();
    let job = |_cancellation: CancellationToken| EditorWork(WorkResult::File(request.run()));
    // A file operation has no deadline. The user ends it with `Ctrl-C` (D-023).
    let submitted = if commits {
        spawner.submit_committing_worker(handle, None, job)
    } else {
        spawner.submit_worker(handle, None, job)
    };
    if let Err(error) = submitted {
        return editor.abandon_file_request(match error {
            SubmitError::Saturated(_) => FileRequestFailure::Saturated,
            SubmitError::InvalidLimits | SubmitError::ShuttingDown => FileRequestFailure::Cancelled,
        });
    }
    Redraw::Skipped
}

/// Hands the analysis of the active buffer to the bounded worker service.
///
/// Highlighting is decoration, so a refused submission only frees the request
/// again and paints nothing. The next transition asks for it once more.
fn submit_analysis_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(request) = editor.take_analysis_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(ANALYSIS_SLOT, &spawner.cancellation_root());
    let submitted = spawner.submit_worker(handle, None, move |cancellation| {
        EditorWork(WorkResult::Analysis(request.run(&cancellation)))
    });
    if submitted.is_err() {
        // The refusal paints nothing, so the log is the one place that holds
        // it. See `docs/responsiveness.md`.
        editor.record_job(JOB_ANALYSIS, MessageLevel::Warning, JOB_REFUSED);
        editor.abandon_analysis_request();
    }
    Redraw::Skipped
}

/// Returns the log outcome of one runtime failure.
///
/// Every outcome is one fixed text, so a job that fails the same way twice
/// collapses into one log entry. See `docs/windows.md`.
const fn job_outcome(error: &RuntimeError) -> &'static str {
    match error {
        RuntimeError::Timeout => "passed its deadline",
        RuntimeError::Cancelled => "was cancelled",
        RuntimeError::WorkerFailure(_) => "failed inside its worker",
        RuntimeError::ProcessSpawn(_) => "did not start",
        RuntimeError::ProcessRead(_) | RuntimeError::ProcessWrite(_) => "lost its pipe",
        RuntimeError::OutputLimit { .. } => "wrote more than its output limit",
    }
}

/// Returns the log severity of one runtime failure.
///
/// A newer request in the same slot cancels the older one, so a cancelled job
/// is a normal state. Every other failure needs attention.
const fn job_level(error: &RuntimeError) -> MessageLevel {
    match error {
        RuntimeError::Cancelled => MessageLevel::Info,
        RuntimeError::Timeout
        | RuntimeError::WorkerFailure(_)
        | RuntimeError::ProcessSpawn(_)
        | RuntimeError::ProcessRead(_)
        | RuntimeError::ProcessWrite(_)
        | RuntimeError::OutputLimit { .. } => MessageLevel::Warning,
    }
}

/// Applies one result of the bounded worker service.
fn complete(
    editor: &mut Session,
    gate: &PublicationGate,
    event: Option<RuntimeEvent<EditorWork>>,
) -> Redraw {
    let Some(event) = event else {
        // The spawner is gone, so no further result can arrive.
        return Redraw::Skipped;
    };
    if !gate.accepts(&event.request) {
        // A newer request owns the slot, so this result is obsolete. The log
        // records the analysis slot alone, because the log collapses one
        // repeated report and two obsolete kinds that alternate would collapse
        // into nothing. See `docs/responsiveness.md`.
        if event.request.slot() == ANALYSIS_SLOT {
            editor.record_job(JOB_ANALYSIS, MessageLevel::Info, JOB_OBSOLETE);
        }
        return Redraw::Skipped;
    }
    match event.result {
        Ok(EditorWork(result)) => publish_result(editor, result),
        Err(error) => match SlotOwner::of(event.request.slot()) {
            Some(owner) => abandon(editor, owner, &error),
            None => {
                debug_assert!(false, "every slot of the main lane has one owner");
                Redraw::Skipped
            }
        },
    }
}

/// Applies the result of one finished job.
fn publish_result(editor: &mut Session, result: WorkResult) -> Redraw {
    match result {
        WorkResult::Recovery(_) => {
            debug_assert!(
                false,
                "recovery work publishes only through its dedicated lane"
            );
            Redraw::Skipped
        }
        WorkResult::File(result) => editor.apply_file_result(result),
        WorkResult::Analysis(result) => editor.apply_analysis_result(result),
        WorkResult::Workspace(result) => editor.apply_workspace_result(result),
        WorkResult::Picker(result) => editor.apply_picker_result(result),
        WorkResult::Completion(result) => editor.apply_completion_result(result),
        WorkResult::Clipboard(output) => editor.apply_clipboard_result(Ok(output)),
        WorkResult::Git(result) => editor.apply_git_result(result),
        WorkResult::Format(result) => editor.apply_format_result(result),
        WorkResult::HostReport(report) => editor.apply_host_report(&report),
    }
}

/// Tells the owner of one slot that its job produced no result.
fn abandon(editor: &mut Session, owner: SlotOwner, error: &RuntimeError) -> Redraw {
    let failure = match error {
        RuntimeError::Timeout => FileRequestFailure::Timeout,
        RuntimeError::Cancelled
        | RuntimeError::WorkerFailure(_)
        | RuntimeError::ProcessSpawn(_)
        | RuntimeError::ProcessRead(_)
        | RuntimeError::ProcessWrite(_)
        | RuntimeError::OutputLimit { .. } => FileRequestFailure::Cancelled,
    };
    match owner {
        SlotOwner::File => editor.abandon_file_request(failure),
        SlotOwner::Workspace => editor.abandon_workspace_request(failure),
        SlotOwner::Picker(slot) => editor.abandon_picker_request(slot, picker_failure(error)),
        // A clipboard command that fails, times out, or is cancelled keeps the
        // unnamed register, so the yank or the paste still holds its value.
        SlotOwner::Clipboard => editor.apply_clipboard_result(Err(command_failure(error))),
        // An analysis that fails, times out, or is cancelled renders plain text
        // and reports nothing, because highlighting is decoration. The log
        // names the outcome instead.
        SlotOwner::Analysis => {
            editor.record_job(JOB_ANALYSIS, job_level(error), job_outcome(error));
            if matches!(error, RuntimeError::Cancelled) {
                // A newer job took the slot, so the text is not at fault.
                editor.abandon_analysis_request();
                Redraw::Skipped
            } else {
                editor.fail_analysis_request()
            }
        }
        // A status read that fails, times out, or is cancelled keeps the marks
        // of the last successful read, because they are decoration.
        SlotOwner::Git => editor.apply_git_result(Err(git_failure(error))),
        // A formatter that fails, times out, or is cancelled leaves the buffer
        // as the user typed it, and the save that waited for it still runs.
        SlotOwner::Format => editor.apply_format_result(Err(FormatterFailure::of(error))),
        // The user asked for the host report, so a probe that fails, times out,
        // or is cancelled opens no buffer and reports the outcome.
        SlotOwner::HostReport => editor.abandon_host_request(host_failure(error)),
        // A walk that fails, times out, or is cancelled leaves the command line
        // without a path list. The user still types the path in full, so the
        // editor keeps nothing to clear and reports nothing. The log names the
        // outcome instead.
        SlotOwner::Completion => {
            editor.record_job(JOB_WALK, job_level(error), job_outcome(error));
            Redraw::Skipped
        }
    }
}

fn complete_recovery(
    editor: &mut Session,
    gate: &PublicationGate,
    event: Option<RuntimeEvent<EditorWork>>,
) -> Redraw {
    let Some(event) = event else {
        return Redraw::Skipped;
    };
    if !gate.accepts(&event.request) {
        return Redraw::Skipped;
    }
    match event.result {
        Ok(EditorWork(WorkResult::Recovery(result))) => editor.apply_recovery_checkpoint(result),
        Ok(_) => {
            debug_assert!(false, "the recovery lane submits only recovery work");
            Redraw::Skipped
        }
        Err(error) => editor.fail_recovery_checkpoint(
            RecoveryLane::from_slot(event.request.slot().get()),
            job_outcome(&error),
        ),
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
