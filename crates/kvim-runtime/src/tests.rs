//! Behavior tests for the bounded runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{
    OutputBound, OutputOverflow, OutputStream, ProcessInput, ProcessOutput, ProcessPurpose,
    ProcessRequest, PublicationGate, RequestSlot, Runtime, RuntimeError, RuntimeLimits,
    SaturatedResource, SubmitError, WorkKind, parallelism,
};

/// The stream bound of a test command, far above what each script writes.
const TEST_OUTPUT_BOUND: OutputBound = OutputBound::Bytes(64 * 1024);

/// Blocks the worker thread until the request is cancelled.
fn until_cancelled(cancellation: CancellationToken) {
    while !cancellation.is_cancelled() {
        std::thread::yield_now();
    }
}

fn shell(script: &str) -> ProcessRequest {
    let mut process = ProcessRequest::new("sh", TEST_OUTPUT_BOUND, TEST_OUTPUT_BOUND);
    process.args = vec!["-c".into(), script.into()];
    process
}

#[test]
fn default_limits_take_the_parallelism_of_the_machine() {
    let limits = RuntimeLimits::default();

    assert!(parallelism() >= 1);
    assert_eq!(limits.workers(), parallelism());
    assert_eq!(limits.processes(), parallelism());
    assert_eq!(limits.blocking_threads(), parallelism());
}

#[test]
fn runtime_limits_reject_only_a_zero_count() {
    assert!(matches!(
        RuntimeLimits::new(0, 1),
        Err(SubmitError::InvalidLimits)
    ));
    assert!(matches!(
        RuntimeLimits::new(1, 0),
        Err(SubmitError::InvalidLimits)
    ));
    let large = parallelism() * 64;
    let limits = RuntimeLimits::new(large, large).unwrap();
    assert_eq!(limits.workers(), large);
    assert_eq!(limits.processes(), large);
}

#[test]
fn default_runtimes_share_the_one_process_pool() {
    let (first, _first_events) = Runtime::<()>::new();
    let (second, _second_events) = Runtime::<()>::new();

    assert!(Arc::ptr_eq(&first.process_permits, &second.process_permits));
}

#[test]
fn the_gate_keeps_only_the_newest_request_of_each_slot() {
    let root = CancellationToken::new();
    let gate = PublicationGate::default();
    let stale = gate.begin(RequestSlot::new(1), &root);
    let other = gate.begin(RequestSlot::new(2), &root);
    let newest = gate.begin(RequestSlot::new(1), &root);

    assert!(stale.cancellation().is_cancelled());
    assert!(!gate.accepts(&stale));
    assert!(gate.accepts(&newest));
    assert!(gate.accepts(&other));
    assert!(newest.id().get() > stale.id().get());

    gate.cancel_all();
    assert!(newest.cancellation().is_cancelled());
    assert!(other.cancellation().is_cancelled());
}

#[test]
fn cancelling_one_gate_slot_revokes_publication_without_touching_other_slots() {
    let root = CancellationToken::new();
    let gate = PublicationGate::default();
    let cancelled = gate.begin(RequestSlot::new(1), &root);
    let other = gate.begin(RequestSlot::new(2), &root);

    gate.cancel_slot(RequestSlot::new(1));

    assert!(cancelled.cancellation().is_cancelled());
    assert!(!gate.accepts(&cancelled));
    assert!(!other.cancellation().is_cancelled());
    assert!(gate.accepts(&other));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_saturation_is_reported_while_result_capacity_remains() {
    let (runtime, mut events) = Runtime::<()>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();

    runtime
        .submit_worker(
            gate.begin(RequestSlot::new(1), &root),
            Duration::from_secs(10),
            until_cancelled,
        )
        .unwrap();

    assert!(matches!(
        runtime.submit_worker(
            gate.begin(RequestSlot::new(2), &root),
            Duration::from_secs(10),
            |_| (),
        ),
        Err(SubmitError::Saturated(SaturatedResource::Workers))
    ));

    root.cancel();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_saturation_is_reported_at_submission() {
    let (runtime, mut events) = Runtime::<()>::with_limits(RuntimeLimits::new(2, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();

    runtime
        .submit_process(
            gate.begin(RequestSlot::new(1), &root),
            shell("sleep 10"),
            |_| (),
        )
        .unwrap();

    assert!(matches!(
        runtime.submit_process(
            gate.begin(RequestSlot::new(2), &root),
            shell("sleep 10"),
            |_| (),
        ),
        Err(SubmitError::Saturated(SaturatedResource::Processes))
    ));

    root.cancel();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn submission_after_the_event_loop_ends_drops_the_result() {
    let (runtime, events) = Runtime::<()>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    drop(events);

    assert!(matches!(
        runtime.submit_worker(gate.begin(RequestSlot::new(1), &root), None, |_| (),),
        Ok(())
    ));

    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_cancelled_before_scheduling_never_runs_its_job() {
    let (runtime, mut events) = Runtime::<()>::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let started = Arc::new(AtomicUsize::new(0));
    let job_started = Arc::clone(&started);

    request.cancel();
    runtime
        .submit_worker(request, Duration::from_secs(10), move |_| {
            job_started.store(1, Ordering::Release);
        })
        .unwrap();

    let event = events.recv().await.unwrap();
    assert_eq!(event.kind, WorkKind::Worker);
    assert!(matches!(event.result, Err(RuntimeError::Cancelled)));
    runtime.shutdown().await;
    assert_eq!(started.load(Ordering::Acquire), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_cancelled_during_work_publishes_no_value() {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());

    runtime
        .submit_worker(request.clone(), Duration::from_secs(10), |cancellation| {
            until_cancelled(cancellation);
            7_u32
        })
        .unwrap();
    request.cancel();

    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));
    runtime.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn an_expired_worker_deadline_reports_timeout() {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (release, parked) = std::sync::mpsc::channel::<()>();

    runtime
        .submit_worker(request, Duration::from_millis(5), move |_| {
            let _released = parked.recv();
            7_u32
        })
        .unwrap();

    // A blocking job holds the clock, so the test lets the worker task start
    // its deadline and then moves the clock past it.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_millis(5)).await;
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Timeout)
    ));
    // The job commits nothing, so the shutdown does not wait for it.
    runtime.shutdown().await;
    drop(release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_counts_until_its_result_is_taken() {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (release, parked) = std::sync::mpsc::channel::<()>();
    assert!(!runtime.has_untaken_results());

    runtime
        .submit_worker(request, None, move |_| {
            let _released = parked.recv();
            7_u32
        })
        .unwrap();
    assert!(runtime.has_untaken_results(), "the job holds its request");

    release.send(()).unwrap();
    assert!(
        runtime.has_untaken_results(),
        "the result waits in the queue"
    );
    assert_eq!(events.recv().await.unwrap().result.unwrap(), 7);
    assert!(!runtime.has_untaken_results(), "the result was taken");
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_cancels_owned_work() {
    let (runtime, _events) = Runtime::<()>::new();
    let gate = PublicationGate::default();
    let started = Arc::new(AtomicUsize::new(0));
    let (cleaned, cleanup) = std::sync::mpsc::channel();
    let job_started = Arc::clone(&started);
    // An independent root proves that shutdown cancels the work itself, not
    // only the requests that share the runtime token.
    let independent_root = CancellationToken::new();
    let request = gate.begin(RequestSlot::new(1), &independent_root);

    runtime
        .submit_worker(request, Duration::from_secs(10), move |cancellation| {
            job_started.store(1, Ordering::Release);
            until_cancelled(cancellation);
            let _ = cleaned.send(());
        })
        .unwrap();
    // Wait until the job holds the worker thread, so the shutdown below finds
    // work that already started.
    while started.load(Ordering::Acquire) == 0 {
        tokio::task::yield_now().await;
    }

    runtime.shutdown().await;
    // The job commits nothing, so it can end after the shutdown.
    cleanup.recv().expect("the cancelled job ends");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_rejects_the_result_of_a_superseded_request() {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    let slot = RequestSlot::new(1);
    let stale = gate.begin(slot, &root);

    runtime
        .submit_worker(stale, Duration::from_secs(10), |cancellation| {
            until_cancelled(cancellation);
            7_u32
        })
        .unwrap();
    let newest = gate.begin(slot, &root);

    let event = events.recv().await.unwrap();
    assert!(!gate.accepts(&event.request));
    assert!(gate.accepts(&newest));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_process_service_captures_bounded_output() {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());

    runtime
        .submit_process(
            request,
            shell("printf stdout; printf stderr >&2"),
            |output| output,
        )
        .unwrap();

    let event = events.recv().await.unwrap();
    assert_eq!(event.kind, WorkKind::Process);
    let output = event.result.unwrap();
    assert_eq!(output.status_code, Some(0));
    assert_eq!(output.stdout, b"stdout");
    assert_eq!(output.stderr, b"stderr");
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_prefix_holds_the_first_bytes_and_stops_the_command() {
    let (runtime, mut events) = Runtime::<ProcessOutput>::new();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();

    // The command never ends by itself, and no deadline ends it. Only the
    // stop at the output limit lets the result arrive.
    let mut endless = shell("while :; do printf 'abcdefg\\n'; done");
    endless.stdout_bound = OutputBound::Bytes(20);
    endless.output_overflow = OutputOverflow::KeepPrefix;
    endless.deadline = None;
    runtime
        .submit_process(gate.begin(RequestSlot::new(1), &root), endless, |output| {
            output
        })
        .unwrap();
    let output = events.recv().await.unwrap().result.unwrap();
    assert!(output.truncated);
    assert_eq!(output.stdout, b"abcdefg\nabcdefg\nabcd");
    assert!(output.stderr.is_empty());

    // An output inside the limit is complete and carries no mark.
    let mut small = shell("printf 12345");
    small.stdout_bound = OutputBound::Bytes(5);
    small.output_overflow = OutputOverflow::KeepPrefix;
    runtime
        .submit_process(gate.begin(RequestSlot::new(2), &root), small, |output| {
            output
        })
        .unwrap();
    let output = events.recv().await.unwrap().result.unwrap();
    assert!(!output.truncated);
    assert_eq!(output.stdout, b"12345");
    assert_eq!(output.status_code, Some(0));

    runtime.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn the_process_deadline_and_the_stream_bounds_are_typed() {
    let (runtime, mut events) = Runtime::<()>::new();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();

    let mut slow = shell("sleep 10");
    slow.deadline = Some(Duration::from_millis(5));
    runtime
        .submit_process(gate.begin(RequestSlot::new(1), &root), slow, |_| ())
        .unwrap();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Timeout)
    ));

    // Each stream has its own bound, so five bytes on each stream fit two
    // bounds of five bytes.
    let mut fitting = shell("printf 12345; printf 67890 >&2");
    fitting.stdout_bound = OutputBound::Bytes(5);
    fitting.stderr_bound = OutputBound::Bytes(5);
    runtime
        .submit_process(gate.begin(RequestSlot::new(2), &root), fitting, |_| ())
        .unwrap();
    assert!(matches!(events.recv().await.unwrap().result, Ok(())));

    // The stream that writes more than its bound is the one that the error
    // names.
    let mut noisy = shell("printf 12; printf 67890 >&2");
    noisy.stdout_bound = OutputBound::Bytes(2);
    noisy.stderr_bound = OutputBound::Bytes(4);
    runtime
        .submit_process(gate.begin(RequestSlot::new(3), &root), noisy, |_| ())
        .unwrap();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::OutputLimit {
            stream: OutputStream::Stderr,
            limit: 4
        })
    ));

    // A bound of zero bytes refuses any output.
    let mut silent = shell("printf x");
    silent.stdout_bound = OutputBound::Bytes(0);
    runtime
        .submit_process(gate.begin(RequestSlot::new(4), &root), silent, |_| ())
        .unwrap();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::OutputLimit {
            stream: OutputStream::Stdout,
            limit: 0
        })
    ));

    runtime.shutdown().await;
}

/// The job that one masking test runs and then releases.
///
/// The pair reports when the blocking job entered its commit and holds it there
/// until the test releases it, so a cancellation always reaches a running job.
struct CommitSeam {
    entered: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

/// Creates one paused job and the seam that controls it.
fn paused_job() -> (
    CommitSeam,
    impl FnOnce(CancellationToken) -> u32 + Send + 'static,
) {
    let (entered_sender, entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let job = move |_cancellation: CancellationToken| {
        entered_sender
            .send(())
            .expect("the test waits for this report");
        released.recv().expect("the test releases this job");
        COMMITTED_VALUE
    };
    (CommitSeam { entered, release }, job)
}

/// The value that one released job returns.
const COMMITTED_VALUE: u32 = 7;

/// The deadline that the committing-deadline test gives its job.
///
/// The test runs on a paused clock, so the deadline holds no real time and
/// no loaded machine can make it expire early.
const COMMIT_DEADLINE: Duration = Duration::from_millis(250);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_committing_job_reports_the_value_that_it_committed() {
    let (runtime, mut events) = Runtime::<u32>::with_limits(RuntimeLimits::new(2, 2).unwrap());
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (seam, job) = paused_job();

    runtime
        .submit_committing_worker(request.clone(), Duration::from_secs(30), job)
        .unwrap();
    seam.entered.recv().expect("the job entered its commit");
    // The cancellation reaches a job that already changed durable state, so the
    // caller must still learn its outcome.
    request.cancel();
    seam.release.send(()).unwrap();

    let event = events.recv().await.expect("the request keeps its slot");
    assert_eq!(event.result.unwrap(), COMMITTED_VALUE);
    runtime.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_committing_job_reports_its_result_after_the_deadline() {
    let (runtime, mut events) = Runtime::<u32>::with_limits(RuntimeLimits::new(2, 2).unwrap());
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (seam, job) = paused_job();

    runtime
        .submit_committing_worker(request, COMMIT_DEADLINE, job)
        .unwrap();
    // The blocking pool runs the closure, so the wait leaves the single
    // thread of the paused runtime free to start it.
    let entered = seam.entered;
    tokio::task::spawn_blocking(move || entered.recv().expect("the closure entered its commit"))
        .await
        .unwrap();
    // The paused clock jumps past the deadline, and the yields let the
    // deadline of the runtime run before the test reads the queue.
    tokio::time::advance(COMMIT_DEADLINE * 2).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert!(
        events.receiver.is_empty(),
        "the reserved slot publishes no timeout while durable work can finish"
    );
    seam.release.send(()).unwrap();

    let event = events.recv().await.expect("the request keeps its slot");
    assert_eq!(event.result.unwrap(), COMMITTED_VALUE);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_optional_job_loses_the_value_that_a_cancellation_displaced() {
    let (runtime, mut events) = Runtime::<u32>::with_limits(RuntimeLimits::new(2, 2).unwrap());
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (seam, job) = paused_job();

    runtime
        .submit_worker(request.clone(), Duration::from_secs(30), job)
        .unwrap();
    seam.entered.recv().expect("the job entered its work");
    request.cancel();
    seam.release.send(()).unwrap();

    let event = events.recv().await.expect("the request keeps its slot");
    assert!(matches!(event.result, Err(RuntimeError::Cancelled)));
    assert_eq!(event.kind, WorkKind::Worker);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_started_shutdown_keeps_the_tracked_tasks_of_its_drain() {
    let (runtime, mut events) = Runtime::<u32>::with_limits(RuntimeLimits::new(2, 2).unwrap());
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let (seam, job) = paused_job();

    runtime
        .submit_committing_worker(request, Duration::from_secs(30), job)
        .unwrap();
    seam.entered.recv().expect("the job entered its commit");
    let drain = runtime.begin_shutdown();

    // The deadline expires while the job still holds its commit, and the drain
    // keeps that job for the caller that returns to the wait.
    assert!(
        tokio::time::timeout(Duration::ZERO, drain.wait())
            .await
            .is_err()
    );
    assert!(!drain.is_empty(), "the drain still owns the paused job");
    seam.release.send(()).unwrap();
    drain.wait().await;

    let event = events.recv().await.expect("the request keeps its slot");
    assert_eq!(event.result.unwrap(), COMMITTED_VALUE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abandoned_job_frees_its_worker_while_its_thread_still_waits() {
    // Only a committing job publishes nothing, because its outcome is unknown.
    for committing in [false, true] {
        let (runtime, mut events) = Runtime::<u32>::with_limits(RuntimeLimits::new(1, 1).unwrap());
        let gate = PublicationGate::default();
        let root = runtime.cancellation_root();
        let slot = RequestSlot::new(1);
        let (entered, started) = std::sync::mpsc::channel();
        let (release, parked) = std::sync::mpsc::channel::<()>();
        let job = move |_| {
            entered.send(()).unwrap();
            let _released = parked.recv();
            1_u32
        };
        let request = gate.begin(slot, &root);
        if committing {
            runtime.submit_committing_worker(request, None, job)
        } else {
            runtime.submit_worker(request, None, job)
        }
        .unwrap();
        started.recv().unwrap();

        gate.abandon_slot(slot);

        // The one worker is free once the runtime gave up the thread.
        loop {
            let next = gate.begin(RequestSlot::new(2), &root);
            match runtime.submit_worker(next, None, |_| 2_u32) {
                Ok(()) => break,
                Err(SubmitError::Saturated(SaturatedResource::Workers)) => {
                    tokio::task::yield_now().await;
                }
                Err(error) => panic!("unexpected refusal: {error}"),
            }
        }
        let mut values = Vec::new();
        loop {
            let event = events.recv().await.unwrap();
            let last = event.request.slot() == RequestSlot::new(2);
            values.push(event.result);
            if last {
                break;
            }
        }
        assert!(
            matches!(
                (committing, values.as_slice()),
                (false, [Err(RuntimeError::Cancelled), Ok(2)]) | (true, [Ok(2)])
            ),
            "committing {committing}: {values:?}"
        );
        runtime.shutdown().await;
        drop(release);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_waits_for_no_job_that_commits_nothing() {
    let (runtime, _events) = Runtime::<u32>::new();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    let (entered, started) = std::sync::mpsc::channel();
    let (release, parked) = std::sync::mpsc::channel::<()>();
    runtime
        .submit_worker(gate.begin(RequestSlot::new(1), &root), None, move |_| {
            entered.send(()).unwrap();
            let _released = parked.recv();
            1
        })
        .unwrap();
    started.recv().unwrap();

    // The job ignores its cancellation and is still parked.
    runtime.shutdown().await;

    drop(release);
}

/// What happens to a committing job before its closure starts.
#[derive(Clone, Copy, Debug)]
enum BeforeStart {
    Shutdown,
    ShutdownThenCancel,
    Cancel,
    ParentCancel,
}

#[tokio::test]
async fn a_shutdown_never_cancels_an_accepted_committing_job() {
    for (before, runs) in [
        (BeforeStart::Shutdown, true),
        (BeforeStart::ShutdownThenCancel, false),
        (BeforeStart::Cancel, false),
        (BeforeStart::ParentCancel, false),
    ] {
        let (runtime, mut events) = Runtime::<u32>::new();
        let gate = PublicationGate::default();
        let parent = match before {
            BeforeStart::ParentCancel => runtime.cancellation_root().child_token(),
            _ => runtime.cancellation_root(),
        };
        let request = gate.begin(RequestSlot::new(1), &parent);
        runtime
            .submit_committing_worker(request.clone(), None, |_| 7)
            .unwrap();
        // One thread runs this test, so the job does not start before a wait.
        let mut drain = None;
        match before {
            BeforeStart::Shutdown => drain = Some(runtime.begin_shutdown()),
            BeforeStart::ShutdownThenCancel => {
                drain = Some(runtime.begin_shutdown());
                request.cancel();
            }
            BeforeStart::Cancel => {
                request.cancel();
                drain = Some(runtime.begin_shutdown());
            }
            // A parent counts only while the runtime runs.
            BeforeStart::ParentCancel => parent.cancel(),
        }

        let result = events.recv().await.unwrap().result;

        if let Some(drain) = drain {
            drain.wait().await;
        }
        assert!(
            matches!(
                (runs, &result),
                (true, Ok(7)) | (false, Err(RuntimeError::Cancelled))
            ),
            "{before:?}: {result:?}"
        );
    }
}

/// A directory of one test, which the drop removes.
struct ScratchDirectory(std::path::PathBuf);

impl ScratchDirectory {
    fn new(name: &str) -> Self {
        let path = tempfile::Builder::new()
            .prefix(&format!("kvim-runtime-{name}-"))
            .tempdir()
            .expect("the temporary directory accepts a directory")
            .keep();
        Self(path)
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Returns a handover request that runs one script with `$1` as the directory.
fn handover(script: &str, directory: &ScratchDirectory) -> ProcessRequest {
    let mut process = shell(script);
    process.args.push("sh".into());
    process.args.push(directory.0.clone().into());
    process.purpose = ProcessPurpose::Handover;
    process
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_ends_with_its_command_and_not_with_its_background_process() {
    let directory = ScratchDirectory::new("handover-background");
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    // The background process inherits the streams, as the owner of a selection
    // does. It ends when the test removes its directory.
    let process = handover(
        "while [ -d \"$1\" ]; do sleep 0.01; done & exit 0",
        &directory,
    );
    runtime
        .submit_process(request, process, |output| output)
        .expect("the runtime is idle");

    let event = events.recv().await.expect("one event");
    assert_eq!(
        event.result.expect("the command ended").status_code,
        Some(0)
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_lets_a_handover_finish() {
    let directory = ScratchDirectory::new("handover-shutdown");
    let (runtime, _events) = Runtime::<()>::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &CancellationToken::new());
    let mut process = handover(
        "while [ ! -e \"$1/go\" ]; do sleep 0.01; done; cat > \"$1/out\"",
        &directory,
    );
    process.stdin = b"text".to_vec();
    runtime
        .submit_process(request, process, |_| ())
        .expect("the runtime is idle");

    let drain = runtime.begin_shutdown();
    std::fs::write(directory.0.join("go"), "").expect("the directory accepts a file");
    drain.wait().await;

    let written = std::fs::read_to_string(directory.0.join("out")).unwrap_or_default();
    assert_eq!(written, "text");
}

/// Runs one command and returns its result.
async fn run(process: ProcessRequest) -> Result<super::ProcessOutput, RuntimeError> {
    let (runtime, mut events) = Runtime::new();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    runtime
        .submit_process(request, process, |output| output)
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .expect("the command ends without a deadline of its own")
        .unwrap();
    runtime.shutdown().await;
    event.result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_that_ends_before_it_reads_its_input_reports_its_status() {
    // The input is larger than a pipe, so the write meets the closed pipe.
    let mut process = shell("echo 'config error' >&2; exit 2");
    process.stdin = vec![b'x'; 2 * 1024 * 1024];
    process.deadline = None;

    let output = run(process).await.expect("the status is the result");

    assert_eq!(output.status_code, Some(2));
    assert_eq!(output.stderr, b"config error\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_built_input_reaches_the_command() {
    let mut process = shell("cat");
    process.stdin = b"ignored".to_vec();
    process.stdin_source = Some(ProcessInput::new(|| Some(b"built".to_vec())));

    let output = run(process).await.expect("the command reads its input");

    assert_eq!(output.stdout, b"built");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_input_that_cannot_be_built_starts_no_command() {
    let directory = ScratchDirectory::new("unbuilt-input");
    let mut process = shell("touch \"$0\"");
    process.args.push(directory.0.join("started").into());
    process.stdin_source = Some(ProcessInput::new(|| None));

    let result = run(process).await;

    assert!(matches!(result, Err(RuntimeError::ProcessWrite(_))));
    assert!(!directory.0.join("started").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_a_command_leaves_behind_holds_no_result() {
    // The background process keeps both output pipes and the input open.
    let mut process = shell("sleep 600 & echo done; echo note >&2");
    process.stdin = vec![b'x'; 2 * 1024 * 1024];
    process.deadline = None;

    let output = run(process).await.expect("the command ended");

    assert_eq!(output.status_code, Some(0));
    assert_eq!(output.stdout, b"done\n");
    assert_eq!(output.stderr, b"note\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unbounded_stream_keeps_each_of_its_bytes() {
    // The output spans many read chunks and exceeds the test bound.
    let mut process = shell("head -c 100000 /dev/zero");
    process.stdout_bound = OutputBound::Unbounded;

    let output = run(process).await.expect("the command ended");

    assert!(!output.truncated);
    assert_eq!(output.stdout.len(), 100_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_that_reads_to_the_end_of_its_input_gets_that_end() {
    let mut process = ProcessRequest::new("tr", TEST_OUTPUT_BOUND, TEST_OUTPUT_BOUND);
    process.args = vec!["a-z".into(), "A-Z".into()];
    process.stdin = b"text\n".to_vec();
    process.deadline = None;

    let output = run(process).await.expect("the command ended");

    assert_eq!(output.stdout, b"TEXT\n");
}

/// The number of rounds that look for a result that arrives before its
/// capacity is free. The fault of EMB-1 is a race between two threads, so one
/// round cannot show it for certain.
const CAPACITY_ROUNDS: usize = 2_000;

/// The rounds of the same search with a process, which costs more to start.
const PROCESS_ROUNDS: usize = 200;

/// Reads one result without a wait between two looks.
///
/// With several threads, the reader then sees the result at the moment that
/// the job sends it, while the job still ends on another thread.
async fn next_result<T>(
    events: &mut super::EventReceiver<T>,
    spin: bool,
) -> super::RuntimeEvent<T> {
    if !spin {
        return events.recv().await.unwrap();
    }
    loop {
        if let Ok(event) = events.try_recv() {
            return event;
        }
        std::hint::spin_loop();
    }
}

/// Reads one result, then submits the next job at once, with a capacity of one.
async fn each_delivered_worker_result_frees_its_slot(committing: bool, spin: bool) {
    let (runtime, mut events) = Runtime::<usize>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    for round in 0..CAPACITY_ROUNDS {
        let request = gate.begin(RequestSlot::new(1), &root);
        let submitted = if committing {
            runtime.submit_committing_worker(request, None, move |_| round)
        } else {
            runtime.submit_worker(request, None, move |_| round)
        };
        assert!(
            submitted.is_ok(),
            "round {round}: the result of the round before was delivered, so its slot is free"
        );
        assert_eq!(next_result(&mut events, spin).await.result.unwrap(), round);
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivered_worker_result_frees_its_slot_with_several_threads() {
    each_delivered_worker_result_frees_its_slot(false, true).await;
    each_delivered_worker_result_frees_its_slot(true, true).await;
}

#[tokio::test]
async fn a_delivered_worker_result_frees_its_slot_with_one_thread() {
    each_delivered_worker_result_frees_its_slot(false, false).await;
    each_delivered_worker_result_frees_its_slot(true, false).await;
}

async fn each_delivered_process_result_frees_its_slot(spin: bool) {
    let (runtime, mut events) = Runtime::<()>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    for round in 0..PROCESS_ROUNDS {
        let request = gate.begin(RequestSlot::new(1), &root);
        assert!(
            runtime
                .submit_process(request, shell("exit 0"), |_| ())
                .is_ok(),
            "round {round}: the result of the round before was delivered, so its slot is free"
        );
        assert!(next_result(&mut events, spin).await.result.is_ok());
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivered_process_result_frees_its_slot_with_several_threads() {
    each_delivered_process_result_frees_its_slot(true).await;
}

#[tokio::test]
async fn a_delivered_process_result_frees_its_slot_with_one_thread() {
    each_delivered_process_result_frees_its_slot(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_job_that_still_runs_keeps_its_slot_after_its_result() {
    let (runtime, mut events) = Runtime::<()>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    let (entered, started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let request = gate.begin(RequestSlot::new(1), &root);
    runtime
        .submit_worker(request.clone(), None, move |_| {
            entered.send(()).unwrap();
            let _ = released.recv();
        })
        .unwrap();
    started.recv().unwrap();
    request.cancel();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));

    // The thread of the cancelled job still runs, so its slot stays taken.
    assert!(matches!(
        runtime.submit_worker(gate.begin(RequestSlot::new(2), &root), None, |_| ()),
        Err(SubmitError::Saturated(SaturatedResource::Workers))
    ));
    release.send(()).unwrap();
    runtime.shutdown().await;
}

#[tokio::test]
async fn the_wait_for_a_worker_ends_when_a_job_ends() {
    let (runtime, mut events) = Runtime::<()>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    let (release, released) = std::sync::mpsc::channel::<()>();
    runtime
        .submit_committing_worker(gate.begin(RequestSlot::new(1), &root), None, move |_| {
            released.recv().unwrap();
        })
        .unwrap();

    assert!(!runtime.has_free_worker(), "the one worker is taken");
    {
        let mut wait = std::pin::pin!(runtime.worker_available());
        assert!(
            poll_once(wait.as_mut()).await.is_none(),
            "the one worker is taken"
        );
        release.send(()).unwrap();
        wait.await;
    }
    assert!(runtime.has_free_worker(), "the ended job freed its worker");
    assert!(
        runtime
            .submit_worker(gate.begin(RequestSlot::new(2), &root), None, |_| ())
            .is_ok()
    );
    assert!(events.recv().await.is_some());
    runtime.shutdown().await;
}

/// Polls one future once, and returns its value when it is ready.
async fn poll_once<F: Future + Unpin>(mut future: F) -> Option<F::Output> {
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(match std::pin::Pin::new(&mut future).poll(context) {
            std::task::Poll::Ready(value) => Some(value),
            std::task::Poll::Pending => None,
        })
    })
    .await
}
