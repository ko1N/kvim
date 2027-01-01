//! Tests for the lanes of the recovery state. They build the state, the sinks,
//! and the facts of the editor, and they never build a session.

use std::path::{Path, PathBuf};

use kvim_core::{CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_path::WorktreeRelativePath;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{FileBuffer, load};

use super::*;
use crate::embed::EditorAccess;
use crate::session::test_unit::{env, message_of, sinks};

/// Opens one file of the workspace as the first buffer of a buffer list.
fn open(env: &Env, directory: &Path, name: &str, text: &str) -> (Buffers, BufferId) {
    std::fs::write(directory.join(name), text).expect("the test writes the file");
    let loaded = load(
        &env.root,
        &WorktreeRelativePath::new(name).expect("the name is relative"),
        &env.settings.files,
    )
    .expect("the file loads");
    let text = TextBuffer::from_text(&loaded.text);
    Buffers::new(FileBuffer::loaded(text, loaded.target, loaded.identity))
}

/// Replaces the whole text of one buffer, which marks it modified.
fn modify(buffers: &mut Buffers, buffer: BufferId, text: &str) {
    let file = buffers.get_mut(buffer).expect("the buffer is loaded");
    let start = file.text().char_position(0).expect("zero is a position");
    let end = file
        .text()
        .char_position(file.text().len_chars())
        .expect("the length is a position");
    let range = CharRange::new(start, end).expect("the range ascends");
    file.text_mut()
        .apply(EditTransaction::single(
            start,
            TextChange::replace(range, text.to_owned()),
        ))
        .expect("the change fits");
}

/// Creates the state of an editor with an injected state directory.
fn state(directory: &Path) -> RecoveryState {
    RecoveryState {
        state_directory: Some(directory.join("state")),
        ..RecoveryState::default()
    }
}

/// Queues the checkpoint of one buffer.
fn queue(state: &mut RecoveryState, env: &Env, buffers: &Buffers, out: &mut Sinks, id: BufferId) {
    state.queue_checkpoint(
        id,
        &mut RecoveryCx {
            env,
            buffers,
            out,
            large: &LargeFiles::default(),
        },
    );
}

/// Returns the change that the lane of one buffer waits to write.
fn pending_change(state: &RecoveryState, buffer: BufferId) -> Option<&Change> {
    state
        .lanes
        .get(&RecoveryLane::Buffer(buffer))?
        .pending
        .as_ref()
        .map(|step| &step.change)
}

/// Returns the result of a job that changed nothing.
fn result(instance: EditorInstanceId, lane: RecoveryLane) -> RecoveryCheckpointResult {
    RecoveryCheckpointResult {
        instance,
        lane,
        protection: Protection::Protected,
        moved: Vec::new(),
        decision: None,
        scan: None,
        failures: Vec::new(),
        change_failed: false,
    }
}

#[test]
fn a_modified_buffer_queues_a_write_and_a_clean_one_a_delete() {
    let directory = TempDir::new("recovery-unit-queue");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    let mut out = sinks();
    let mut state = state(&directory.path);

    queue(&mut state, &env, &buffers, &mut out, id);
    assert!(matches!(pending_change(&state, id), Some(Change::Delete)));

    modify(&mut buffers, id, "edited\n");
    queue(&mut state, &env, &buffers, &mut out, id);
    assert!(matches!(pending_change(&state, id), Some(Change::Write(_))));
    assert_eq!(state.lanes.len(), 1, "one lane serves one buffer");
}

#[test]
fn nothing_is_queued_without_a_state_directory_or_with_recovery_off() {
    let directory = TempDir::new("recovery-unit-off");
    let mut env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();

    let mut without = RecoveryState::default();
    queue(&mut without, &env, &buffers, &mut out, id);
    assert!(without.lanes.is_empty());

    env.settings.files.recovery_enabled = false;
    let mut off = state(&directory.path);
    queue(&mut off, &env, &buffers, &mut out, id);
    assert!(off.lanes.is_empty());
}

#[test]
fn a_job_is_taken_once_and_runs_until_its_result() {
    let directory = TempDir::new("recovery-unit-take");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    assert!(state.has_queued_work());
    assert!(!state.has_submitted_work());

    let job = state.take(env.instance).expect("one job waits");
    assert_eq!(job.lane(), RecoveryLane::Buffer(id));
    assert!(state.take(env.instance).is_none(), "the job runs once");
    assert!(state.has_submitted_work());
    assert!(!state.has_queued_work());

    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };
    let step = state
        .apply(job.run(), &mut cx)
        .expect("the result belongs to the running job");
    assert!(step.effects.is_empty());
    assert!(!state.has_submitted_work());
}

#[test]
fn a_saturated_submission_returns_the_job_and_reports_once() {
    let directory = TempDir::new("recovery-unit-saturated");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);

    for _ in 0..2 {
        let job = state.take(env.instance).expect("the job waits");
        let mut cx = RecoveryCx {
            env: &env,
            buffers: &buffers,
            out: &mut out,
            large: &LargeFiles::default(),
        };
        let redraw = state.refuse(job, RecoverySubmissionFailure::Saturated, &mut cx);
        assert_eq!(redraw, Redraw::Skipped);
        assert!(state.has_queued_work(), "the job returns to its lane");
    }

    let log = out.messages.log.snapshot();
    assert_eq!(
        log.matches("the worker service accepted no job").count(),
        1,
        "{log}"
    );
}

#[test]
fn a_failed_job_pauses_its_lane_until_a_newer_request() {
    let directory = TempDir::new("recovery-unit-fail");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    let job = state.take(env.instance).expect("the job waits");

    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };
    let redraw = state.fail(job.lane(), "passed its deadline", &mut cx);
    assert_eq!(redraw, Redraw::Skipped);
    assert!(
        !state.has_queued_work(),
        "a failed step waits for a newer request"
    );
    assert!(out.messages.log.snapshot().contains("passed its deadline"));

    queue(&mut state, &env, &buffers, &mut out, id);
    assert!(state.has_queued_work(), "a newer request permits one retry");
}

#[test]
fn a_newer_delete_runs_at_once_after_a_failed_job() {
    let directory = TempDir::new("recovery-unit-delete");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    let job = state.take(env.instance).expect("the job waits");

    // The buffer becomes clean while the job runs, so a deletion waits behind it.
    state.close(id, &buffers);
    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };
    let _ = state.fail(job.lane(), "passed its deadline", &mut cx);

    assert!(state.has_queued_work());
    let job = state.take(env.instance).expect("the deletion runs");
    assert!(matches!(job.step.change, Change::Delete));
    assert!(job.step.close);
}

#[test]
fn closing_a_buffer_asks_no_more_and_keeps_the_decisions_that_run() {
    let directory = TempDir::new("recovery-unit-close");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    state.candidates.insert(
        id,
        Listing {
            ask: Ask::Due { total: 0 },
            records: Vec::new(),
        },
    );

    state.close(id, &buffers);

    assert_eq!(state.candidates[&id].ask, Ask::Done);
    let pending = state.lanes[&RecoveryLane::Buffer(id)]
        .pending
        .as_ref()
        .expect("the lane waits to delete");
    assert!(matches!(pending.change, Change::Delete));
    assert!(pending.close);
}

#[test]
fn a_record_is_kept_while_the_lane_did_not_warn() {
    let directory = TempDir::new("recovery-unit-keeps");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    assert!(!state.keeps_record(id, &buffers), "no lane yet");
    queue(&mut state, &env, &buffers, &mut out, id);
    assert!(state.keeps_record(id, &buffers));
}

#[test]
fn a_result_of_another_editor_or_of_no_running_job_changes_nothing() {
    let directory = TempDir::new("recovery-unit-foreign");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    let lane = RecoveryLane::Buffer(id);
    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };

    let foreign = result(EditorInstanceId::allocate(), lane);
    assert!(state.apply(foreign, &mut cx).is_none());
    let idle = result(env.instance, lane);
    assert!(state.apply(idle, &mut cx).is_none(), "no job runs yet");
    assert!(state.has_queued_work(), "the waiting job stays");
}

#[test]
fn an_unprotected_result_warns_once_and_a_failed_change_keeps_the_step() {
    let directory = TempDir::new("recovery-unit-warn");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    let lane = RecoveryLane::Buffer(id);
    let _ = state.take(env.instance).expect("the job waits");

    let mut unprotected = result(env.instance, lane);
    unprotected.protection = Protection::Unprotected;
    unprotected.change_failed = true;
    let step = state
        .apply(
            unprotected,
            &mut RecoveryCx {
                env: &env,
                buffers: &buffers,
                out: &mut out,
                large: &LargeFiles::default(),
            },
        )
        .expect("the result belongs to the running job");
    assert_eq!(step.redraw, Redraw::Needed);
    let message = message_of(&out).expect("the warning shows").text();
    assert!(message.contains("main.rs holds"), "{message}");
    assert!(
        state.lanes[&lane].pending.is_some(),
        "the failed change waits for a retry"
    );

    // A newer request resumes the lane. The second result warns no more.
    queue(&mut state, &env, &buffers, &mut out, id);
    let _ = state.take(env.instance).expect("the retry runs");
    let mut again = result(env.instance, lane);
    again.protection = Protection::Unprotected;
    let step = state
        .apply(
            again,
            &mut RecoveryCx {
                env: &env,
                buffers: &buffers,
                out: &mut out,
                large: &LargeFiles::default(),
            },
        )
        .expect("the result belongs to the running job");
    assert_eq!(step.redraw, Redraw::Skipped);
}

#[test]
fn a_scan_that_finds_nothing_says_so_and_a_closed_lane_goes() {
    let directory = TempDir::new("recovery-unit-scan");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    modify(&mut buffers, id, "edited\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    queue(&mut state, &env, &buffers, &mut out, id);
    state.close(id, &buffers);
    let lane = RecoveryLane::Buffer(id);
    let _ = state.take(env.instance).expect("the closing job waits");

    let mut scanned = result(env.instance, lane);
    scanned.scan = Some(Ok(RecoveryScan::default()));
    let step = state
        .apply(
            scanned,
            &mut RecoveryCx {
                env: &env,
                buffers: &buffers,
                out: &mut out,
                large: &LargeFiles::default(),
            },
        )
        .expect("the result belongs to the running job");

    assert!(step.effects.is_empty(), "a scan needs no other unit");
    assert_eq!(step.redraw, Redraw::Needed);
    let message = message_of(&out).expect("the scan reports").text();
    assert_eq!(message, "main.rs holds no recovery record");
    assert!(
        !state.lanes.contains_key(&lane),
        "a closing job removes its lane"
    );
}

#[test]
fn a_recover_request_queues_a_scan_and_a_question_needs_a_listing() {
    let directory = TempDir::new("recovery-unit-recover");
    let mut env = env(&directory.path);
    let (buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    let mut out = sinks();
    let mut state = state(&directory.path);

    let redraw = state.recover(
        id,
        &mut RecoveryCx {
            env: &env,
            buffers: &buffers,
            out: &mut out,
            large: &LargeFiles::default(),
        },
    );
    assert_eq!(redraw, Redraw::Needed);
    let pending = state.lanes[&RecoveryLane::Buffer(id)]
        .pending
        .as_ref()
        .expect("the lane waits to scan");
    assert!(pending.scan);
    assert!(state.next_question(id, &env, &buffers).is_none());

    // A view-only editor reads no record.
    env.access = EditorAccess::ViewOnly;
    let mut idle = RecoveryState::default();
    let redraw = idle.recover(
        id,
        &mut RecoveryCx {
            env: &env,
            buffers: &buffers,
            out: &mut out,
            large: &LargeFiles::default(),
        },
    );
    assert_eq!(redraw, Redraw::Needed);
    assert!(idle.lanes.is_empty());
    assert_eq!(
        message_of(&out).expect("the refusal reports").text(),
        "main.rs holds no recovery record"
    );
}

#[test]
fn a_decision_needs_its_own_editor_a_listed_record_and_a_lane() {
    let directory = TempDir::new("recovery-unit-decide");
    let env = env(&directory.path);
    let (buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    let identity = |instance| RecoveryIdentity {
        instance,
        buffer: id,
        serial: 1,
        path: buffers
            .get(id)
            .and_then(FileBuffer::target)
            .expect("the buffer has a target")
            .location(),
    };
    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };

    assert_eq!(
        state.decide(
            &identity(EditorInstanceId::allocate()),
            RecoveryDecision::Defer,
            &mut cx
        ),
        Err(RecoveryDecisionError::WrongInstance)
    );
    assert_eq!(
        state.decide(&identity(env.instance), RecoveryDecision::Defer, &mut cx),
        Err(RecoveryDecisionError::Stale),
        "no record is listed"
    );
}

#[test]
fn a_detached_lane_runs_a_move_of_the_records_of_a_renamed_file() {
    let directory = TempDir::new("recovery-unit-move");
    let env = env(&directory.path);
    let mut state = state(&directory.path);
    let from = PathBuf::from("old.rs");
    let to = PathBuf::from("new.rs");

    state.queue_move(from.clone(), to.clone(), &env);
    state.queue_move(from, to, &env);

    assert_eq!(state.lanes.len(), 2, "each move owns one detached lane");
    assert!(state.has_queued_work());
    let job = state.take(env.instance).expect("a move waits");
    assert!(matches!(job.lane(), RecoveryLane::Detached(_)));
    assert!(job.step.close, "a detached job releases its name");
}

#[test]
fn nothing_is_announced_without_a_listed_candidate() {
    let directory = TempDir::new("recovery-unit-events");
    let env = env(&directory.path);
    let (buffers, _) = open(&env, &directory.path, "main.rs", "disk\n");
    let mut out = sinks();
    let mut state = state(&directory.path);

    assert!(state.candidates(env.instance, &buffers).is_empty());
    state.publish_pending_events(env.instance, &buffers, &mut out);
    assert!(out.reduction.events.take().is_none());
}

#[test]
fn an_open_without_a_claim_publishes_nothing_and_an_unprotected_one_warns() {
    let directory = TempDir::new("recovery-unit-publish");
    let env = env(&directory.path);
    let (buffers, id) = open(&env, &directory.path, "main.rs", "disk\n");
    let mut out = sinks();
    let mut state = state(&directory.path);
    let handle =
        || RecoveryHandle::new(directory.path.join("state"), directory.path.join("main.rs"));
    let mut cx = RecoveryCx {
        env: &env,
        buffers: &buffers,
        out: &mut out,
        large: &LargeFiles::default(),
    };

    assert!(!state.publish(id, None, &mut cx), "no claim, no report");
    assert!(state.lanes.is_empty());

    let scan = RecoveryScan {
        undecided: Vec::new(),
        open_elsewhere: true,
        protection: Protection::Unprotected,
    };
    let opened = Box::new(OpenedRecovery {
        handle: handle(),
        scan: Ok(scan),
    });
    assert!(
        state.publish(id, Some(opened), &mut cx),
        "a message took the line"
    );
    assert!(state.lanes.contains_key(&RecoveryLane::Buffer(id)));
    let log = cx.out.messages.log.snapshot();
    assert!(
        log.contains("main.rs is open in another kvim process"),
        "{log}"
    );
    assert!(log.contains("main.rs holds"), "{log}");
    assert!(state.lanes[&RecoveryLane::Buffer(id)].warned);

    // A failed claim reports to the log and publishes nothing.
    let failed = Box::new(OpenedRecovery {
        handle: handle(),
        scan: Err(io::Error::other("the lock file did not open")),
    });
    assert!(!state.publish(id, Some(failed), &mut cx));
    assert!(
        cx.out
            .messages
            .log
            .snapshot()
            .contains("the lock file did not open")
    );
}
