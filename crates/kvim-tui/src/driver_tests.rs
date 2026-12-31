use std::ops::Not;
use std::path::{Path, PathBuf};

use kvim_input::Command;
use ratatui::layout::Rect;

use kvim_runtime::RuntimeLimits;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;

use super::*;
use crate::clipboard::SessionClipboard;
use crate::embed::EditorEvent;
use crate::session::{RunState, WAIT_NOTICE_DELAY, test_root};
use crate::tree::GENERATED_NAMES;

/// The publication slot of the parked job of one shutdown test.
const PARKED_SLOT: RequestSlot = RequestSlot::new(99);

/// The text that the fixture file holds before one save.
const ORIGINAL: &str = "one\n";

/// The elapsed time that every transition of these tests reports.
const NOW: Duration = Duration::ZERO;

/// Polls one future once with a waker that wakes nothing.
///
/// A future that must never complete, or that is ready already, costs no time
/// window.
fn now_or_never<F: std::future::Future>(future: F) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => Some(output),
        std::task::Poll::Pending => None,
    }
}

/// Reports whether one poll of a future leaves it pending.
fn is_pending<F: std::future::Future>(future: F) -> bool {
    now_or_never(future).is_none()
}

/// The report of a workspace that no watcher observes.
const WATCH_MISSING_NOTE: &str =
    "the workspace watcher could not start; the file tree updates on a refresh";

#[tokio::test]
async fn recovery_uses_capacity_independent_from_a_saturated_normal_worker_lane() {
    let directory = TempDir::new("driver-recovery-lane");
    let path = directory.write("main.rs", ORIGINAL);
    let settings = EditorSettings::default();
    let mut editor = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    )
    .with_state_directory(directory.join("state"));
    let _ = editor.open_path(path);
    let request = editor.take_file_request().unwrap();
    let _ = editor.apply_file_result(request.run());
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('i'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('a'))), NOW);

    let limits = RuntimeLimits::new(1, 1).unwrap();
    let (runtime, results) = Runtime::<EditorWork>::with_limits(limits);
    let mut driver = EditorDriver::new(editor.instance(), runtime, results);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let parked = driver
        .gate
        .begin(PARKED_SLOT, &driver.spawner.cancellation_root());
    driver
        .spawner
        .submit_committing_worker(parked, None, move |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            EditorWork(WorkResult::HostReport(String::new()))
        })
        .unwrap();
    entered_rx.await.unwrap();

    let _ = driver.dispatch(&mut editor).unwrap();
    let completed = driver.recv().await;
    let _ = driver.apply(&mut editor, completed, NOW).unwrap();

    release_tx.send(()).unwrap();
    let _ = driver.shutdown(&mut editor, None).await.unwrap();
}

/// Runs the recovery drain against a lane whose one worker is taken.
///
/// The submission of the record is refused, so the drain must wait for the
/// worker. It must also return to its caller during that wait, in a host with
/// one thread as well (ARCH-10).
async fn the_recovery_drain_waits_for_a_taken_worker() {
    let directory = TempDir::new("driver-recovery-drain-wait");
    let path = directory.write("main.rs", ORIGINAL);
    let mut editor = editor_at(&directory.path).with_state_directory(directory.join("state"));
    let _ = editor.open_path(path);
    let request = editor.take_file_request().unwrap();
    let _ = editor.apply_file_result(request.run());
    type_one_character(&mut editor);
    assert!(editor.has_queued_recovery_work());

    let limits = RuntimeLimits::new(1, 1).unwrap();
    let (spawner, mut results) = Runtime::<EditorWork>::with_limits(limits);
    let gate = PublicationGate::default();
    // The job that takes the worker belongs to another gate, so its result is
    // obsolete for the drain, as the result of a replaced request is.
    let other_gate = PublicationGate::default();
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let (entered, started) = tokio::sync::oneshot::channel();
    spawner
        .submit_committing_worker(
            other_gate.begin(PARKED_SLOT, &spawner.cancellation_root()),
            None,
            move |_| {
                entered.send(()).unwrap();
                let _released = parked.recv();
                EditorWork(WorkResult::HostReport(String::new()))
            },
        )
        .unwrap();
    started.await.unwrap();

    {
        let drain = drive_recovery_until_idle(&mut editor, &spawner, &gate, &mut results);
        tokio::pin!(drain);
        tokio::select! {
            biased;
            () = &mut drain => panic!("the record cannot be written while the worker is taken"),
            () = tokio::task::yield_now() => {}
        }
        release.send(()).unwrap();
        drain.await;
    }

    assert!(!editor.has_queued_recovery_work());
    assert!(!editor.has_submitted_recovery_work());
    spawner.shutdown().await;
}

#[tokio::test]
async fn the_recovery_drain_waits_for_a_taken_worker_with_one_thread() {
    the_recovery_drain_waits_for_a_taken_worker().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_recovery_drain_waits_for_a_taken_worker_with_several_threads() {
    the_recovery_drain_waits_for_a_taken_worker().await;
}

#[tokio::test]
async fn one_dispatch_hands_a_refused_format_and_the_save_behind_it_to_their_services() {
    let directory = TempDir::new("driver-dispatch-save");
    let path = directory.write("main.rs", "one\n");
    let settings = EditorSettings::default();
    let root = path
        .parent()
        .expect("the temporary file holds a parent directory")
        .to_path_buf();
    let mut editor = Session::new(Rect::new(0, 0, 80, 24), settings, test_root(root));
    let _ = editor.open_path(path);
    let request = editor
        .take_file_request()
        .expect("the open queued one file request");
    let _ = editor.apply_file_result(request.run());
    // One typed character leaves the buffer with an unsaved change.
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('i'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('a'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Esc)), NOW);
    assert!(editor.buffer().is_modified());

    let (runtime, _results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let (recovery_runtime, _recovery_results) =
        Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let gate = PublicationGate::default();
    let recovery_gate = PublicationGate::default();
    // The editor runs without language services, so the formatter request of
    // the save reaches no server.
    let mut language = None;
    let mut awaiting_worker = false;
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    let redraw = dispatch(
        &mut editor,
        &runtime,
        &gate,
        &recovery_runtime,
        &recovery_gate,
        &mut language,
        &mut awaiting_worker,
    );

    assert_eq!(
        redraw,
        Redraw::Needed,
        "the refused formatter request names its state on the message line"
    );
    assert!(
        editor.take_file_request().is_none(),
        "the dispatch hands the save to the worker service inside one iteration, \
             so the write never waits for the next terminal event"
    );
    recovery_runtime.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn one_dispatch_runs_the_external_formatter_and_the_save_behind_it() {
    let directory = TempDir::new("driver-dispatch-format");
    // The Nix adapter declares an external formatter, so the save reaches
    // the bounded process service instead of a language server.
    let path = directory.write("flake.nix", "{  }\n");
    let settings = EditorSettings::default();
    let root = path
        .parent()
        .expect("the temporary file holds a parent directory")
        .to_path_buf();
    let mut editor = Session::new(Rect::new(0, 0, 80, 24), settings, test_root(root));
    let _ = editor.open_path(path);
    let request = editor
        .take_file_request()
        .expect("the open queued one file request");
    let _ = editor.apply_file_result(request.run());
    // One typed character leaves the buffer with an unsaved change, so the
    // save behind the formatter writes the file.
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('i'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(' '))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Esc)), NOW);

    let (runtime, mut results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let (recovery_runtime, _recovery_results) =
        Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let gate = PublicationGate::default();
    let recovery_gate = PublicationGate::default();
    let mut language = None;
    let mut awaiting_worker = false;
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    let _ = dispatch(
        &mut editor,
        &runtime,
        &gate,
        &recovery_runtime,
        &recovery_gate,
        &mut language,
        &mut awaiting_worker,
    );

    assert!(
        editor.take_file_request().is_none(),
        "the save waits for the formatter answer"
    );
    // The same dispatch also started the directory read of the file tree,
    // so the loop applies every result until the formatter answers.
    let mut answered = false;
    for _ in 0..DISPATCH_PASSES_MAX + PICKER_DISPATCH_MAX {
        let event = results
            .recv()
            .await
            .expect("every accepted request produces one result");
        answered |= event.request.slot() == FORMAT_SLOT;
        let _ = complete(&mut editor, &gate, Some(event));
        if answered {
            break;
        }
    }
    assert!(
        answered,
        "the dispatch handed the run to the process service"
    );

    // A host without the program answers a typed failure, and a host with
    // it answers a document. The save follows either answer.
    assert!(
        editor.take_file_request().is_some(),
        "the formatter answer completes the save that waited for it"
    );
    recovery_runtime.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_registration_that_fails_reports_that_no_watcher_runs() {
    // The start places no watch, so it accepts the root that the deferred
    // registration then refuses.
    let directory = TempDir::new("driver-missing-watch-root");
    let root = test_root(directory.path.clone());
    std::fs::remove_dir_all(&directory.path)
        .expect("the fixture root exists before watcher registration");
    // The gate holds every test of this binary that builds one platform
    // watcher, so one deadline measures the watcher and not the suite.
    let _platform_watcher = crate::session::PLATFORM_WATCHER.lock().await;
    let mut watcher = FileWatcher::start(root, &GENERATED_NAMES).ok();
    assert!(
        watcher.is_some(),
        "the start defers every platform call, so it refuses no root"
    );

    let batch = next_watch_batch(&mut watcher).await;

    assert!(batch.is_none(), "the ended stream publishes no burst");
    assert!(
        watcher.is_none(),
        "the loop drops the ended watch instead of reading it again"
    );
    assert!(
        is_pending(next_watch_batch(&mut watcher)),
        "the loop then waits for its other events alone"
    );

    let mut editor = Session::new(
        Rect::new(0, 0, 80, 24),
        EditorSettings::default(),
        test_root(std::env::current_dir().expect("the test process holds a working directory")),
    );
    let redraw = publish_watch(&mut editor, batch.as_ref());

    assert_eq!(
        redraw,
        Redraw::Needed,
        "the report changes the message line, so one frame follows it"
    );
    assert_eq!(
        editor
            .message()
            .map_or_else(String::new, |message| message.text().to_owned()),
        WATCH_MISSING_NOTE,
    );
}

/// The steps that one test runs before it gives up on a result.
///
/// One open queues the read, the directory listing, the Git status, and the
/// analysis, so the bound covers every result of that chain.
const DRIVER_STEPS_MAX: usize = 16;

/// The shutdown deadline that one test passes to the code under test. No test
/// waits for it: the shutdown ends when the work ends.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

/// The modules that the structural check reads.
fn source_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Returns every production module of this crate except the driver itself.
///
/// A `tests.rs`, `*_tests.rs`, or `test_support.rs` file holds test code, so
/// it names a submission or a terminal owner to drive one. The driver is the
/// module under test, so it owns both.
fn production_modules() -> Vec<PathBuf> {
    let mut modules = Vec::new();
    collect_modules(&source_directory(), &mut modules);
    modules
}

/// Reads the production modules of one directory and of each directory below.
fn collect_modules(directory: &Path, modules: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("the crate holds its own source directory") {
        let path = entry
            .expect("the source directory lists its entries")
            .path();
        if path.is_dir() {
            collect_modules(&path, modules);
            continue;
        }
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let skip = path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name == "driver.rs"
                || name == "tests.rs"
                || name == "test_support.rs"
                || name.ends_with("_tests.rs")
        });
        if !skip {
            modules.push(path);
        }
    }
}

/// Creates one editor over one temporary workspace.
fn editor_at(root: &Path) -> Session {
    let settings = EditorSettings::default();
    Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(root.to_path_buf()),
    )
}

/// Runs one host step: one dispatch, one wait, and one transition.
async fn step(driver: &mut EditorDriver, editor: &mut Session) {
    let _ = driver.dispatch(editor);
    let completed = driver.recv().await;
    let _ = driver.apply(editor, completed, NOW);
}

/// Loads one file through the driver, like the host loop does.
async fn open_through(driver: &mut EditorDriver, editor: &mut Session, path: PathBuf) {
    editor.open_path(path);
    for _ in 0..DRIVER_STEPS_MAX {
        step(driver, editor).await;
        if editor.active_buffer().path().is_some() {
            return;
        }
    }
    panic!("one open queues fewer results than the step bound");
}

/// Leaves the active buffer with one unsaved change.
fn type_one_character(editor: &mut Session) {
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('i'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char('a'))), NOW);
    let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Esc)), NOW);
    assert!(editor.buffer().is_modified());
}

/// Waits until the running save reached the file.
///
/// A masked job starts its blocking work before it writes, so a changed file
/// proves that the job entered its commit. No cancellation can drop its
/// result after that point, which is the seam that the two shutdown tests
/// below need. See `docs/embedding.md`.
///
/// The file system reports no event for this write, so the wait yields the
/// thread to the other tasks between two reads. It sets no time window: the
/// nextest kill time stops a save that never arrives.
async fn wait_for_commit(path: &Path, before: &str) {
    while !std::fs::read_to_string(path).is_ok_and(|text| text != before) {
        tokio::task::yield_now().await;
    }
}

/// Reports whether the editor published the fact of one completed write.
fn published_a_write(editor: &mut Session) -> bool {
    let mut written = false;
    while let Some(published) = editor.take_event() {
        written |= matches!(published.event, EditorEvent::FileWritten { .. });
    }
    written
}

#[tokio::test]
async fn wrong_instance_completion_is_rejected_before_clock_or_result_mutation() {
    let first_root = TempDir::new("driver-owner-first");
    let second_root = TempDir::new("driver-owner-second");
    let mut first_editor = editor_at(&first_root.path);
    let mut second_editor = editor_at(&second_root.path);
    let (first_spawner, first_results) =
        Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let (second_spawner, second_results) =
        Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut first_driver = EditorDriver::new(first_editor.instance(), first_spawner, first_results);
    let mut second_driver =
        EditorDriver::new(second_editor.instance(), second_spawner, second_results);

    let _ = first_driver.dispatch(&mut first_editor).unwrap();
    let _ = second_driver.dispatch(&mut second_editor).unwrap();
    let completion = first_driver.recv().await;
    let second_completion = second_driver.recv().await;
    while second_editor.take_event().is_some() {}
    assert_eq!(second_editor.clock(), Duration::ZERO);

    let error = second_driver
        .apply(&mut second_editor, completion, Duration::from_secs(60))
        .expect_err("release builds reject another driver's completion");
    assert_eq!(second_editor.clock(), Duration::ZERO);
    assert!(second_editor.take_event().is_none());
    second_driver
        .apply(&mut second_editor, second_completion, Duration::ZERO)
        .expect("rejection leaves the receiver's request state available");
    first_driver
        .apply(&mut first_editor, error.into_completed(), Duration::ZERO)
        .expect("the owner accepts its recovered completion");

    assert!(
        first_driver
            .shutdown(&mut first_editor, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        second_driver
            .shutdown(&mut second_editor, None)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_driver_submits_every_syntax_request_through_the_caller_spawner() {
    let directory = TempDir::new("driver-analysis");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);

    editor.open_path(path);
    let mut analyses = 0;
    for _ in 0..DRIVER_STEPS_MAX {
        let _ = driver.dispatch(&mut editor);
        assert!(
            editor.take_analysis_request().is_none(),
            "the dispatch hands every syntax request to the spawner, so no \
                 request stays behind for this loop to run"
        );
        let completed = driver.recv().await;
        if let Outcome::Work(event) = &completed.outcome
            && let Some(event) = event.as_ref()
            && event.request.slot() == ANALYSIS_SLOT
        {
            analyses += 1;
        }
        let _ = driver.apply(&mut editor, completed, NOW);
        if analyses > 0 {
            break;
        }
    }

    assert_eq!(
        analyses, 1,
        "the parse and the highlight query ran on the worker service"
    );
    let drain = driver
        .shutdown(&mut editor, None)
        .await
        .expect("the driver owns this editor");
    assert!(drain.is_none(), "every task of this editor finished");
}

#[tokio::test]
async fn shutdown_drains_a_checkpoint_and_its_ordered_cleanup_successor() {
    let directory = TempDir::new("driver-shutdown-recovery-drain");
    let path = directory.write("main.rs", ORIGINAL);
    let mut editor = editor_at(&directory.path).with_state_directory(directory.join("state"));
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    type_one_character(&mut editor);
    let _ = driver.dispatch(&mut editor);
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    let _ = driver.dispatch(&mut editor);

    let drain = driver
        .shutdown(&mut editor, None)
        .await
        .expect("the driver owns this editor");

    assert!(drain.is_none());
    assert!(!editor.has_queued_recovery_work());
    assert!(!editor.has_submitted_recovery_work());
}

#[tokio::test]
async fn a_shutdown_waits_for_the_committed_write_and_publishes_its_fact() {
    let directory = TempDir::new("driver-shutdown-write");
    let path = directory.write("main.rs", ORIGINAL);
    let saved = path.clone();
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    type_one_character(&mut editor);

    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    // The one dispatch refuses the formatter and hands the save behind it to
    // the worker service inside the same iteration.
    let _ = driver.dispatch(&mut editor);
    wait_for_commit(&saved, ORIGINAL).await;
    assert!(published_a_write(&mut editor).not(), "the write still runs");

    // The shutdown cancels every pre-commit request, and the write masks
    // that cancellation, so its reserved slot still publishes its fact.
    let drain = driver
        .shutdown(&mut editor, None)
        .await
        .expect("the driver owns this editor");

    assert!(drain.is_none(), "the write finished inside the deadline");
    assert!(
        published_a_write(&mut editor),
        "a completed write always publishes its mandatory fact"
    );
}

#[tokio::test]
async fn an_expired_deadline_returns_the_drain_that_publishes_the_write() {
    let directory = TempDir::new("driver-shutdown-drain");
    let path = directory.write("main.rs", ORIGINAL);
    let saved = path.clone();
    let mut editor = editor_at(&directory.path);
    let limits = RuntimeLimits::new(4, 4).expect("every capacity of this fixture is above zero");
    let (spawner, results) = Runtime::<EditorWork>::with_limits(limits);
    // One parked job holds the tracked work past the deadline, so the
    // shutdown below reaches its expiry with certainty.
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let gate = PublicationGate::default();
    let handle = gate.begin(PARKED_SLOT, &spawner.cancellation_root());
    // A shutdown waits for committing work alone, so the parked job commits.
    spawner
        .submit_committing_worker(handle, None, move |_cancellation| {
            let _released = parked.recv();
            EditorWork(WorkResult::HostReport(String::new()))
        })
        .expect("the fresh spawner holds worker capacity");
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    type_one_character(&mut editor);

    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    let _ = driver.dispatch(&mut editor);
    wait_for_commit(&saved, ORIGINAL).await;
    let drain = driver
        .shutdown(&mut editor, Duration::ZERO)
        .await
        .expect("the driver owns this editor")
        .expect("the parked job holds the tracked work past the deadline");

    assert!(
        published_a_write(&mut editor).not(),
        "the drain still owns the fact of the write"
    );
    release
        .send(())
        .expect("the parked job still waits for its release");
    let _redraw = drain
        .complete(&mut editor)
        .await
        .expect("the drain owns this editor");

    assert!(
        published_a_write(&mut editor),
        "the resumed drain publishes the mandatory fact before the host \
             stops its runtime"
    );
}

#[tokio::test]
async fn a_shutdown_right_after_a_yank_still_writes_the_clipboard() {
    // The exit can follow the yank before the loop took the write command, or
    // while the command runs.
    for (dispatched, deadline) in [
        (false, Some(SHUTDOWN_WAIT)),
        (true, Some(SHUTDOWN_WAIT)),
        (false, None),
        (true, None),
    ] {
        let directory = TempDir::new("driver-clipboard-exit");
        let target = directory.join("clipboard");
        let mut editor = Session::new(
            Rect::new(0, 0, 80, 24),
            EditorSettings::default(),
            test_root(directory.path.clone()),
        )
        .with_session_clipboard(SessionClipboard::deferred_into(target.clone()));
        for key in ['i', 'a'] {
            let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(key))), NOW);
        }
        let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Esc)), NOW);
        for key in ['y', 'y'] {
            let _ = editor.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(key))), NOW);
        }
        let (runtime, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
        let mut driver = EditorDriver::new(editor.instance(), runtime, results);
        if dispatched {
            let _ = driver.dispatch(&mut editor).unwrap();
        }

        let drain = driver.shutdown(&mut editor, deadline).await.unwrap();
        assert!(drain.is_none(), "dispatched: {dispatched} {deadline:?}");

        let written = std::fs::read_to_string(&target).unwrap_or_default();
        assert_eq!(written, "a\n", "dispatched: {dispatched} {deadline:?}");
    }
}

/// Waits until the driver holds the result of the running file operation, and
/// applies every other one.
async fn receive_file_result(driver: &mut EditorDriver, editor: &mut Session) -> Completed {
    for _ in 0..DRIVER_STEPS_MAX {
        let completed = driver.recv().await;
        if matches!(&completed.outcome, Outcome::Work(event)
            if matches!(event.as_ref(), Some(event) if event.request.slot() == FILE_SLOT
                && event.result.is_ok()))
        {
            return completed;
        }
        let _ = driver.apply(editor, completed, NOW);
    }
    panic!("one open queues fewer results than the step bound");
}

/// Loads the file that the session already asked for.
async fn load(driver: &mut EditorDriver, editor: &mut Session) {
    let _ = driver.dispatch(editor);
    let completed = receive_file_result(driver, editor).await;
    let _ = driver.apply(editor, completed, NOW);
}

/// Puts a job that never ends in the place of the queued file operation, as a
/// thread that waits in the system does. The sender releases it.
async fn hang_file_job(
    driver: &mut EditorDriver,
    editor: &mut Session,
    commits: bool,
) -> std::sync::mpsc::Sender<()> {
    let _replaced = editor
        .take_file_request()
        .expect("the transition queued one file request");
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let (entered, started) = tokio::sync::oneshot::channel();
    let handle = driver
        .gate
        .begin(FILE_SLOT, &driver.spawner.cancellation_root());
    let job = move |_| {
        entered.send(()).unwrap();
        let _released = parked.recv();
        EditorWork(WorkResult::HostReport(String::new()))
    };
    if commits {
        driver.spawner.submit_committing_worker(handle, None, job)
    } else {
        driver.spawner.submit_worker(handle, None, job)
    }
    .expect("the spawner holds worker capacity");
    // A job that did not start yet is stopped by its cancellation alone.
    started.await.unwrap();
    release
}

fn ctrl_c(editor: &mut Session) {
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('c'))), NOW);
}

#[tokio::test]
async fn a_stopped_open_stops_neither_the_next_open_nor_the_exit() {
    let directory = TempDir::new("driver-stopped-open");
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    let mut parked = Vec::new();

    for round in 0..3 {
        editor.open_path(directory.write(&format!("hung{round}.txt"), "hung\n"));
        parked.push(hang_file_job(&mut driver, &mut editor, false).await);
        ctrl_c(&mut editor);

        let next = directory.write(&format!("next{round}.txt"), "next\n");
        editor.open_path(next.clone());
        load(&mut driver, &mut editor).await;
        assert_eq!(editor.active_buffer().path(), Some(next.as_path()));
    }

    let drain = driver.shutdown(&mut editor, None).await.unwrap();
    assert!(drain.is_none(), "no hung thread holds the exit");
    drop(parked);
}

#[tokio::test]
async fn a_late_result_of_a_stopped_open_never_reaches_the_editor() {
    let directory = TempDir::new("driver-late-result");
    let first = directory.write("first.txt", "first\n");
    let second = directory.write("second.txt", "second\n");
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    editor.open_path(first);
    let _ = driver.dispatch(&mut editor);
    // The result of the open waits while the user stops it.
    let late = receive_file_result(&mut driver, &mut editor).await;
    ctrl_c(&mut editor);
    editor.open_path(second.clone());

    let _ = driver.apply(&mut editor, late, NOW);

    assert_eq!(
        editor.active_buffer().path(),
        None,
        "the result was dropped"
    );
    load(&mut driver, &mut editor).await;
    assert_eq!(editor.active_buffer().path(), Some(second.as_path()));
}

#[tokio::test]
async fn the_exit_does_not_wait_for_an_abandoned_write() {
    let directory = TempDir::new("driver-abandoned-write");
    let path = directory.write("main.rs", ORIGINAL);
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    type_one_character(&mut editor);
    let _ = editor.apply_command(Command::SaveBufferAndClose, None, None, NOW);
    // The formatter has no server, so the dispatch moves on to the write.
    while let Some(request) = editor.take_language_request() {
        let _ = editor
            .apply_language_dispatch(&request, Err(kvim_language::LspError::NoServerDeclared));
    }
    let release = hang_file_job(&mut driver, &mut editor, true).await;
    ctrl_c(&mut editor);
    assert_eq!(editor.run_state(), RunState::Finished);

    let drain = driver.shutdown(&mut editor, None).await.unwrap();

    assert!(drain.is_none());
    drop(release);
}

#[tokio::test]
async fn a_shutdown_right_after_a_save_still_writes_the_file() {
    let directory = TempDir::new("driver-save-at-exit");
    let path = directory.write("main.rs", ORIGINAL);
    let saved = path.clone();
    let mut editor = editor_at(&directory.path);
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    type_one_character(&mut editor);
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    // The formatter has no server, so the dispatch moves on to the write.
    let _ = driver.dispatch(&mut editor);
    while let Some(request) = editor.take_language_request() {
        let _ = editor
            .apply_language_dispatch(&request, Err(kvim_language::LspError::NoServerDeclared));
    }
    let _ = driver.dispatch(&mut editor);

    // One thread runs this test, so the accepted write did not start yet.
    let drain = driver.shutdown(&mut editor, None).await.unwrap();

    assert!(drain.is_none());
    assert_ne!(std::fs::read_to_string(saved).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn a_shutdown_without_a_deadline_waits_for_every_write_and_record() {
    let directory = TempDir::new("driver-shutdown-no-deadline");
    let path = directory.write("main.rs", ORIGINAL);
    let saved = path.clone();
    let mut editor = editor_at(&directory.path).with_state_directory(directory.join("state"));
    let (spawner, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::default());
    let mut driver = EditorDriver::new(editor.instance(), spawner, results);
    open_through(&mut driver, &mut editor, path).await;
    // A write in another slot that does not end yet.
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let (entered, started) = tokio::sync::oneshot::channel();
    let handle = driver
        .gate
        .begin(PARKED_SLOT, &driver.spawner.cancellation_root());
    driver
        .spawner
        .submit_committing_worker(handle, None, move |_| {
            entered.send(()).unwrap();
            let _released = parked.recv();
            EditorWork(WorkResult::HostReport(String::new()))
        })
        .expect("the spawner holds worker capacity");
    started.await.unwrap();
    type_one_character(&mut editor);
    let _ = editor.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    let _ = driver.dispatch(&mut editor);
    wait_for_commit(&saved, ORIGINAL).await;

    {
        let shutdown = driver.shutdown(&mut editor, None);
        tokio::pin!(shutdown);
        tokio::select! {
            biased;
            _ = &mut shutdown => panic!("the exit left a write behind"),
            () = tokio::task::yield_now() => {}
        }
        release.send(()).unwrap();
        assert!(shutdown.await.unwrap().is_none());
    }

    assert_ne!(std::fs::read_to_string(saved).unwrap(), ORIGINAL);
    assert!(published_a_write(&mut editor));
    assert!(!editor.has_queued_recovery_work());
    assert!(!editor.has_submitted_recovery_work());
}

#[test]
fn no_module_beside_the_driver_hands_work_to_a_spawner() {
    // The driver owns every submission, so no other module can start
    // filesystem, process, Git, formatter, or Tree-sitter work. See
    // `docs/responsiveness.md`.
    const SUBMISSIONS: [&str; 4] = [
        "submit_worker(",
        "submit_committing_worker(",
        "submit_process(",
        "submit_streamed_process(",
    ];
    let mut checked = 0;
    for path in production_modules() {
        // A module of the driver directory is a part of the driver.
        if path
            .parent()
            .is_some_and(|parent| parent.ends_with("driver"))
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("every module is readable text");
        for call in SUBMISSIONS {
            assert!(
                !source.contains(call),
                "{} calls {call}, but the driver owns every submission",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(checked > 1, "the check read the modules of this crate");
}

#[test]
fn no_module_of_this_crate_owns_the_terminal() {
    // The `kvim` binary is the only terminal owner. This crate holds the
    // visible state and the presentation of one editor, so it never enters
    // raw mode, never enters the alternate screen, never reads the terminal
    // event stream, never installs a signal handler or a panic hook, and
    // never writes to standard output. See `docs/architecture.md` and
    // `docs/embedding.md`.
    const TERMINAL_OWNERS: [&str; 8] = [
        "TerminalSession",
        "CrosstermControl",
        "TerminationSource",
        "EventSource",
        "CrosstermBackend",
        "enable_raw_mode",
        "EnterAlternateScreen",
        "set_hook",
    ];
    let mut checked = 0;
    for path in production_modules() {
        let source = std::fs::read_to_string(&path).expect("every module is readable text");
        for owner in TERMINAL_OWNERS {
            assert!(
                !source.contains(owner),
                "{} names {owner}, but the binary owns the terminal",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(checked > 1, "the check read the modules of this crate");
}

#[test]
fn the_session_builds_the_analysis_request_and_never_runs_it() {
    // `session/analysis.rs` owns the inert `AnalysisRequest` value and calls the
    // adapter once, inside `AnalysisRequest::run`. The worker service is the
    // only caller of that method, and the check above proves that the driver
    // owns every submission. The terminal event loop of the `kvim` binary
    // therefore names no syntax value at all, and its own guard proves that.
    let owner = std::fs::read_to_string(source_directory().join("session/analysis.rs"))
        .expect("the analysis module of the session is readable text");
    assert_eq!(
        owner.matches(".analyze(").count(),
        1,
        "one call of the adapter exists, and `AnalysisRequest::run` owns it"
    );
    assert_eq!(
        owner.matches("AnalysisRequest::run").count(),
        0,
        "the session builds the request and never runs it"
    );
}

/// Parks the one worker of a driver, and returns the channel that releases it.
async fn park_the_worker(driver: &EditorDriver) -> std::sync::mpsc::Sender<()> {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let parked = driver
        .gate
        .begin(PARKED_SLOT, &driver.spawner.cancellation_root());
    driver
        .spawner
        .submit_worker(parked, None, move |_| {
            entered_tx.send(()).unwrap();
            let _released = release_rx.recv();
            EditorWork(WorkResult::HostReport(String::new()))
        })
        .unwrap();
    entered_rx.await.unwrap();
    release_tx
}

/// A session that queued the open of one file, and a driver with one worker.
fn session_with_a_queued_open(name: &str) -> (TempDir, Session, EditorDriver) {
    let directory = TempDir::new(name);
    let path = directory.write("main.rs", ORIGINAL);
    let mut editor = Session::new(
        Rect::new(0, 0, 80, 24),
        EditorSettings::default(),
        test_root(directory.path.clone()),
    );
    let (runtime, results) = Runtime::<EditorWork>::with_limits(RuntimeLimits::new(1, 1).unwrap());
    let driver = EditorDriver::new(editor.instance(), runtime, results);
    // The first tree read of the editor is not under test.
    let _ = editor.take_workspace_request();
    let _ = editor.open_path(path);
    (directory, editor, driver)
}

#[tokio::test]
async fn the_driver_reports_outstanding_work_from_dispatch_until_the_last_result() {
    let (_directory, mut editor, mut driver) = session_with_a_queued_open("driver-outstanding");
    assert!(!driver.has_outstanding_work(), "nothing was dispatched");

    let _ = driver.dispatch(&mut editor).unwrap();
    assert!(driver.has_outstanding_work(), "the open runs");

    // The open ends in one or two results, and the host stops at the first
    // dispatch that leaves nothing outstanding.
    while driver.has_outstanding_work() {
        let completed = driver.recv().await;
        let _ = driver.apply(&mut editor, completed, NOW).unwrap();
        let _ = driver.dispatch(&mut editor).unwrap();
    }
    assert!(
        editor.active_buffer().target().is_some(),
        "the open finished"
    );
}

#[tokio::test]
async fn a_queued_open_waits_for_a_worker_names_its_wait_and_then_runs() {
    let (_directory, mut editor, mut driver) = session_with_a_queued_open("driver-queued-open");
    let release = park_the_worker(&driver).await;

    let _ = driver.dispatch(&mut editor).unwrap();
    assert!(
        driver.awaiting_worker,
        "the open stays queued while the worker is busy"
    );
    let _ = editor.tick(WAIT_NOTICE_DELAY);
    assert_eq!(
        editor.message().map(|message| message.text.as_str()),
        Some("opening main.rs; Ctrl-C stops waiting"),
        "the wait names the open after the delay, as a running open does"
    );

    release.send(()).unwrap();
    // The next result frees the worker, and the dispatch after it submits the
    // open. The loop ends when the open finished.
    for _ in 0..8 {
        let completed = driver.recv().await;
        let _ = driver.apply(&mut editor, completed, NOW).unwrap();
        let _ = driver.dispatch(&mut editor).unwrap();
        if editor.active_buffer().target().is_some() {
            break;
        }
    }
    assert!(
        editor.active_buffer().target().is_some(),
        "the waiting open ran after the worker became free"
    );
}

#[tokio::test]
async fn ctrl_c_stops_a_queued_open_and_a_free_worker_never_runs_it() {
    let (_directory, mut editor, mut driver) = session_with_a_queued_open("driver-stopped-open");
    let release = park_the_worker(&driver).await;
    let _ = driver.dispatch(&mut editor).unwrap();
    assert!(driver.awaiting_worker);

    let _ = editor.stop_waiting(NOW);
    let _ = driver.dispatch(&mut editor).unwrap();

    release.send(()).unwrap();
    // The parked job ends on a blocking thread, so the test waits for its result.
    // Every other event comes from a task of this single-thread runtime, so the
    // yields below let all of them run before the drain reads them.
    loop {
        let completed = driver.recv().await;
        let parked = matches!(&completed.outcome, Outcome::Work(event)
            if event.as_ref().as_ref().is_some_and(|event| event.request.slot() == PARKED_SLOT));
        let _ = driver.apply(&mut editor, completed, NOW).unwrap();
        let _ = driver.dispatch(&mut editor).unwrap();
        if parked {
            break;
        }
    }
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    while let Some(completed) = now_or_never(driver.recv()) {
        let _ = driver.apply(&mut editor, completed, NOW).unwrap();
        let _ = driver.dispatch(&mut editor).unwrap();
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
    }
    // Every later wait stays pending, because the stopped open queued no work.
    assert!(
        editor.active_buffer().target().is_none(),
        "a free worker never runs the stopped open"
    );
}
