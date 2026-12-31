//! Tests for the recovery records of the session and for the recovery question.

use ratatui::layout::Rect;

use kvim_input::Command;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::{DirectorySyncFailure, TempDir, fail_next_save_directory_sync};
use kvim_workspace::{
    BufferPathUpdate, DurableOutcome, MutationOutcome, RECOVERY_NAMES_MAX, RecoveryBaseline,
    WorkspaceResult,
};

use crate::embed::{EditorEvent, EditorInstanceId};
use crate::session::confirm::ConfirmedAction;
use crate::session::recovery::{Change, RecoveryRefused};
use crate::session::test_root;

use super::*;
use crate::session::test_support::*;

#[test]
fn restore_is_one_undo_step_for_every_file_state() {
    for (disk, expected) in [
        (Some("disk\n"), RecoveryStatus::Current),
        (Some("newer\n"), RecoveryStatus::FileChanged),
        (None, RecoveryStatus::FileGone),
    ] {
        let directory = TempDir::new("session-recovery-restore");
        let path = directory.write("main.rs", "disk\n");
        write_recovery_for_open_file(
            &directory,
            &path,
            RecoveryBaseline::saved("disk\n"),
            "recovered\n",
        );
        match disk {
            Some(text) => std::fs::write(&path, text).expect("the test changes the file"),
            None => std::fs::remove_file(&path).expect("the test removes the file"),
        }
        let mut session = recovery_session(&directory, &path);
        let opened = session.buffer().to_string();
        let identity = session
            .pending_recovery()
            .expect("recovery asks for a choice");
        assert_eq!(session.recovery_candidates()[0].1, expected);

        session
            .decide_recovery(&identity, RecoveryDecision::Restore)
            .expect("the candidate is listed");
        run_recovery_work(&mut session);

        assert_eq!(session.buffer().to_string(), "recovered\n");
        assert!(session.buffer().is_modified());
        assert!(session.pending_recovery().is_none());
        // The restored record is the record of this session now.
        holds_texts(&directory, &["recovered\n"]);
        press(&mut session, 'u');
        assert_eq!(session.buffer().to_string(), opened);
        run_recovery_work(&mut session);
        holds_texts(&directory, &[]);
    }
}

#[test]
fn an_undecided_record_stays_through_edit_save_reload_and_forced_quit() {
    let directory = TempDir::new("session-recovery-later");
    let path = directory.write("main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = recovery_session(&directory, &path);
    let identity = session.pending_recovery().expect("the record is listed");
    session
        .decide_recovery(&identity, RecoveryDecision::Defer)
        .expect("the candidate is listed");

    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n", "Adisk\n"]);

    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    run_file_request(&mut session);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);

    type_keys(&mut session, "iB");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    run_command(&mut session, "e!");
    run_file_request(&mut session);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);

    type_keys(&mut session, "iC");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    run_command(&mut session, "q!");
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);
}

#[test]
fn a_save_deletes_the_record_only_after_a_durable_rename() {
    for (failure, records) in [
        (DirectorySyncFailure::Unsupported, &[][..]),
        (DirectorySyncFailure::Failed, &["Aone\n"][..]),
    ] {
        let directory = TempDir::new("session-recovery-directory-sync");
        let path = directory.write("main.rs", "one\n");
        let mut session = recovery_session(&directory, &path);
        type_keys(&mut session, "iA");
        press_code(&mut session, KeyCode::Esc);
        run_recovery_work(&mut session);

        press_ctrl(&mut session, 's');
        refuse_language_requests(&mut session);
        fail_next_save_directory_sync(failure);
        run_file_request(&mut session);
        run_recovery_work(&mut session);

        holds_texts(&directory, records);
        assert_eq!(session.buffer().is_modified(), !records.is_empty());
    }
}

#[test]
fn undo_to_the_saved_text_deletes_the_record_and_redo_writes_it() {
    let directory = TempDir::new("session-recovery-undo");
    let path = directory.write("main.rs", "one\n");
    let mut session = recovery_session(&directory, &path);
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    press(&mut session, 'u');
    run_recovery_work(&mut session);
    holds_texts(&directory, &[]);

    press_ctrl(&mut session, 'r');
    run_recovery_work(&mut session);
    holds_texts(&directory, &["Aone\n"]);
}

#[test]
fn two_sessions_on_one_file_keep_their_own_records() {
    let directory = TempDir::new("session-recovery-two");
    let path = directory.write("main.rs", "disk\n");
    let mut first = recovery_session(&directory, &path);
    type_keys(&mut first, "iA");
    run_recovery_work(&mut first);

    let mut second = recovery_session(&directory, &path);
    assert_eq!(message(&second), "main.rs is open in another kvim process");
    assert!(
        second.pending_recovery().is_none(),
        "a record of a living session is no crash record"
    );
    type_keys(&mut second, "iB");
    run_recovery_work(&mut second);
    holds_texts(&directory, &["Adisk\n", "Bdisk\n"]);
}

#[test]
fn a_decision_on_a_taken_or_missing_record_is_refused() {
    let directory = TempDir::new("session-recovery-refused");
    let path = directory.write("main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut first = recovery_session(&directory, &path);
    let mut second = recovery_session(&directory, &path);
    let identity = second.pending_recovery().expect("the record is listed");
    let holder = first.pending_recovery().expect("the record is listed");
    first
        .decide_recovery(&holder, RecoveryDecision::Restore)
        .expect("the candidate is listed");
    run_recovery_work(&mut first);

    assert_eq!(
        refusal(&mut second, &identity, RecoveryDecision::Discard),
        RecoveryRefused::Held
    );
    // The restored record belongs to the first session, so its discarded
    // changes take the record with them.
    run_command(&mut first, "q!");
    run_recovery_work(&mut first);
    holds_texts(&directory, &[]);
    assert_eq!(
        refusal(&mut second, &identity, RecoveryDecision::Restore),
        RecoveryRefused::Gone
    );
    assert_eq!(second.buffer().to_string(), "disk\n");
}

#[test]
fn a_file_without_a_free_name_edits_without_protection() {
    let directory = TempDir::new("session-recovery-full");
    let path = directory.write("main.rs", "disk\n");
    // One session holds the first name. A copy of its record fills every other
    // name, so no name is free, and the test needs no further session.
    let mut holder = recovery_session(&directory, &path);
    type_keys(&mut holder, "iA");
    run_recovery_work(&mut holder);
    let first = record_path_of(&directory, &holder);
    let bytes = std::fs::read(&first).expect("the holder wrote its record");
    let stem = first
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("the record name is text")
        .to_owned();
    for index in 1..RECOVERY_NAMES_MAX {
        std::fs::write(first.with_file_name(format!("{stem}.{index}.kvr")), &bytes)
            .expect("the state directory takes the copy");
    }

    let mut session = recovery_session(&directory, &path);
    assert_eq!(
        message(&session),
        "main.rs holds 588 recovery records; new edits have no crash protection until you \
         restore or discard one with :recover"
    );
    type_keys(&mut session, "iB");
    run_recovery_work(&mut session);
    assert_eq!(session.buffer().to_string(), "Bdisk\n");
    holds_texts(&directory, &["Adisk\n"; RECOVERY_NAMES_MAX as usize]);
    drop(holder);
}

#[test]
fn a_recovery_decision_answers_only_its_own_editor_and_candidate() {
    let directory = TempDir::new("session-recovery-address");
    let path = directory.write("main.rs", "disk\n");
    let record_path = write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut settings = EditorSettings::default();
    settings.files.recovery_max_bytes = 4;
    let mut bounded = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    )
    .with_state_directory(directory.join("state"));
    bounded.open_path(path.clone());
    run_file_request(&mut bounded);
    assert!(bounded.pending_recovery().is_none());
    assert!(record_path.exists());
    drop(bounded);

    let mut session = recovery_session(&directory, &path);
    let identity = session.pending_recovery().expect("the record is listed");
    let mut wrong = identity.clone();
    wrong.instance = EditorInstanceId::allocate();
    assert_eq!(
        session.decide_recovery(&wrong, RecoveryDecision::Defer),
        Err(RecoveryDecisionError::WrongInstance)
    );
    wrong = identity.clone();
    wrong.serial += 1;
    assert_eq!(
        session.decide_recovery(&wrong, RecoveryDecision::Discard),
        Err(RecoveryDecisionError::Stale)
    );
    assert!(record_path.exists());

    session
        .decide_recovery(&identity, RecoveryDecision::Discard)
        .expect("the candidate is listed");
    run_recovery_work(&mut session);
    assert!(!record_path.exists());
    assert_eq!(session.buffer().to_string(), "disk\n");
}

#[test]
fn recovery_checkpoints_submit_once_and_coalesce_the_newest_pending_edit() {
    let directory = TempDir::new("session-recovery-coalescing");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);

    press(&mut session, 'i');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "a command that changes no text queues no checkpoint"
    );
    press(&mut session, 'a');
    let first = session
        .take_recovery_checkpoint()
        .expect("the first accepted edit queues immediately");
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "one active checkpoint is submitted once"
    );
    press(&mut session, 'b');
    press(&mut session, 'c');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "new edits coalesce while the active checkpoint runs"
    );

    let first_revision = written(&first).revision();
    let _ = session.apply_recovery_checkpoint(first.run());
    let pending = session
        .take_recovery_checkpoint()
        .expect("completion releases the newest pending checkpoint");
    assert!(written(&pending).revision() > first_revision);
    assert_eq!(written(&pending).text(), "abcone\n");
}

#[test]
fn lifecycle_cleanup_removes_records_only_after_current_save_or_destructive_discard() {
    for action in ["save", "reload", "quit-all", "forced-quit"] {
        let directory = TempDir::new("session-recovery-lifecycle-cleanup");
        let path = directory.write("main.rs", "one\n");
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        session.open_path(path);
        run_file_request(&mut session);
        press(&mut session, 'i');
        press(&mut session, 'a');
        press_code(&mut session, KeyCode::Esc);
        let checkpoint = session.take_recovery_checkpoint().unwrap();
        let record_path = record_path_of(&directory, &session);
        let _ = session.apply_recovery_checkpoint(checkpoint.run());
        assert!(record_path.exists());

        match action {
            "save" => {
                press_ctrl(&mut session, 's');
                run_file_request(&mut session);
            }
            "reload" => {
                run_command(&mut session, "e");
                answer(&mut session, "y");
                run_file_request(&mut session);
            }
            "quit-all" => run_command(&mut session, "qa!"),
            "forced-quit" => run_command(&mut session, "q!"),
            _ => unreachable!(),
        }
        run_recovery_work(&mut session);
        assert!(
            !record_path.exists(),
            "{action} removes the recovery record"
        );
        assert!(session.pending_recovery().is_none());
    }
}

#[test]
fn cancelled_reload_and_quit_keep_the_recovery_record() {
    for action in ["reload", "quit"] {
        let directory = TempDir::new("session-recovery-lifecycle-cancel");
        let path = directory.write("main.rs", "one\n");
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        session.open_path(path);
        run_file_request(&mut session);
        press(&mut session, 'i');
        press(&mut session, 'a');
        press_code(&mut session, KeyCode::Esc);
        let checkpoint = session.take_recovery_checkpoint().unwrap();
        let record_path = record_path_of(&directory, &session);
        let _ = session.apply_recovery_checkpoint(checkpoint.run());

        if action == "reload" {
            run_command(&mut session, "e");
            answer(&mut session, "n");
        } else {
            run_command(&mut session, "q");
        }

        assert!(record_path.exists(), "cancelled {action} keeps recovery");
        assert!(session.take_recovery_checkpoint().is_none());
    }
}

#[test]
fn failed_save_preserves_the_committed_recovery_record() {
    let directory = TempDir::new("session-recovery-failed-save");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();
    let record_path = record_path_of(&directory, &session);
    let _ = session.apply_recovery_checkpoint(checkpoint.run());
    std::fs::write(path, "external\n").expect("the test changes the file");

    press_ctrl(&mut session, 's');
    run_file_request(&mut session);

    assert!(session.buffer().is_modified());
    assert!(record_path.exists());
    assert!(session.take_recovery_checkpoint().is_none());
}

#[test]
fn stale_save_keeps_a_newer_checkpoint_instead_of_deleting_recovery() {
    let directory = TempDir::new("session-recovery-stale-save-cleanup");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let save = session.take_file_request().unwrap().run();
    press(&mut session, 'b');
    let _ = session.apply_file_result(save);

    let newest = session
        .take_recovery_checkpoint()
        .expect("the stale save retains the newer live edit");
    assert_eq!(
        written(&newest).baseline(),
        &RecoveryBaseline::saved("aone\n")
    );
}

#[test]
fn a_clean_window_close_does_not_discard_a_recovery_candidate() {
    let directory = TempDir::new("session-recovery-clean-close");
    let path = directory.write("main.rs", "disk\n");
    let record_path = write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);

    run_command(&mut session, "q");
    run_recovery_work(&mut session);

    assert!(record_path.exists());
}

#[test]
fn cleanup_failure_warns_without_changing_the_successful_save_fact() {
    let directory = TempDir::new("session-recovery-cleanup-failure");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    run_recovery_work(&mut session);
    press_ctrl(&mut session, 's');
    run_file_request(&mut session);
    let cleanup = session.take_recovery_checkpoint().unwrap();
    let record_path = record_path_of(&directory, &session);
    std::fs::remove_file(&record_path).expect("the test wrote the record");
    std::fs::create_dir_all(&record_path).expect("the test blocks record deletion");
    let _ = session.apply_recovery_checkpoint(cleanup.run());

    assert!(!session.buffer().is_modified(), "the save remains current");
    assert!(message(&session).contains("written"));
    assert!(session.out.messages.log.snapshot().contains("recovery"));
}

#[test]
fn save_keeps_an_active_checkpoint_as_the_barrier_for_a_newer_edit() {
    let directory = TempDir::new("session-recovery-save-barrier");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    press(&mut session, 'b');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "the pre-save checkpoint remains the ordering barrier"
    );

    let _ = session.apply_recovery_checkpoint(active.run());
    let newest = session
        .take_recovery_checkpoint()
        .expect("the post-save edit follows the completed checkpoint");
    assert_eq!(written(&newest).text(), "abone\n");
    assert_eq!(
        written(&newest).baseline(),
        &RecoveryBaseline::saved("aone\n"),
        "the successor uses the new saved baseline"
    );
}

#[test]
fn clean_save_suppresses_obsolete_work_after_the_active_completion() {
    let directory = TempDir::new("session-recovery-clean-save");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.apply_recovery_checkpoint(active.run());
    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the clean save orders cleanup after the active write");
    let _ = session.apply_recovery_checkpoint(cleanup.run());

    assert!(session.take_recovery_checkpoint().is_none());
    assert!(!session.has_queued_recovery_work());
    assert!(!session.has_submitted_recovery_work());
}

#[test]
fn path_retarget_keeps_the_active_checkpoint_as_the_new_target_barrier() {
    let directory = TempDir::new("session-recovery-retarget-barrier");
    let path = directory.write("main.rs", "one\n");
    let moved = directory.join("moved.rs");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let buffer = session.active();
    let active = session.take_recovery_checkpoint().unwrap();

    let _ = session.apply_workspace_result(WorkspaceResult::Mutated {
        outcome: DurableOutcome::Committed(MutationOutcome {
            replaced: Vec::new(),
            updates: vec![BufferPathUpdate {
                buffer,
                path: moved.clone(),
            }],
            changed: Vec::new(),
            selection: None,
            moved: Vec::new(),
        }),
    });
    press(&mut session, 'b');
    assert!(session.take_recovery_checkpoint().is_none());

    let _ = session.apply_recovery_checkpoint(active.run());
    let newest = session
        .take_recovery_checkpoint()
        .expect("the retargeted edit follows the old-target checkpoint");
    assert_eq!(newest.step.target, moved);
    assert_eq!(written(&newest).text(), "abone\n");
}

#[test]
fn unload_with_active_recovery_work_removes_bookkeeping_on_completion() {
    let directory = TempDir::new("session-recovery-unload-barrier");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_code(&mut session, KeyCode::Esc);
    let buffer = session.active();
    let active = session.take_recovery_checkpoint().unwrap();

    press(&mut session, 'u');
    assert!(!session.buffer().is_modified());
    type_keys(&mut session, " x");
    assert_ne!(session.active(), buffer);
    assert!(
        session
            .recovery
            .lanes
            .contains_key(&RecoveryLane::Buffer(buffer))
    );

    let _ = session.apply_recovery_checkpoint(active.run());
    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the unload orders cleanup after the active write");
    let _ = session.apply_recovery_checkpoint(cleanup.run());
    assert!(
        !session
            .recovery
            .lanes
            .contains_key(&RecoveryLane::Buffer(buffer))
    );
}

#[test]
fn cancelled_recovery_submission_preserves_successor_delete_intent() {
    let directory = TempDir::new("session-recovery-cancelled-delete");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.refuse_recovery_checkpoint(active, RecoverySubmissionFailure::Cancelled);

    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the cancelled active write preserves its cleanup successor");
    assert!(matches!(cleanup.step.change, Change::Delete));
}

#[test]
fn failed_recovery_job_preserves_successor_delete_intent() {
    let directory = TempDir::new("session-recovery-failed-delete");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let buffer = session.active();
    let _active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.fail_recovery_checkpoint(RecoveryLane::Buffer(buffer), "passed its deadline");

    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the failed active write preserves its cleanup successor");
    assert!(matches!(cleanup.step.change, Change::Delete));
}

#[test]
fn saturated_recovery_checkpoint_stays_queued_for_a_later_dispatch() {
    let directory = TempDir::new("session-recovery-failure");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();

    let _ = session.refuse_recovery_checkpoint(checkpoint, RecoverySubmissionFailure::Saturated);
    assert!(
        session.take_recovery_checkpoint().is_some(),
        "capacity saturation keeps the checkpoint ready for later driver progress"
    );
    assert!(session.take_recovery_checkpoint().is_none());
}

#[test]
fn recovery_checkpoints_are_independent_between_buffers() {
    let directory = TempDir::new("session-recovery-buffers");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(first_path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_code(&mut session, KeyCode::Esc);
    let first = session.take_recovery_checkpoint().unwrap();

    session.open_path(second_path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'b');
    press_code(&mut session, KeyCode::Esc);
    let second = session.take_recovery_checkpoint().unwrap();
    assert_ne!(first.lane(), second.lane());

    let _ = session.apply_recovery_checkpoint(second.run());
    let _ = session.apply_recovery_checkpoint(first.run());
}

#[test]
fn wrong_instance_recovery_completion_cannot_advance_checkpoint_state() {
    let directory = TempDir::new("session-recovery-instance");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();
    let mut result = checkpoint.run();
    result.instance = EditorInstanceId::allocate();

    let _ = session.apply_recovery_checkpoint(result);
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "a wrong-instance completion leaves the active checkpoint submitted"
    );
}

#[test]
fn each_key_of_the_dialog_decides_the_record() {
    for (key, text, records, report) in [
        ('r', "recovered\n", &["recovered\n"][..], RESTORED),
        ('d', "disk\n", &[][..], DISCARDED),
        ('l', "disk\n", &["recovered\n"][..], KEPT),
    ] {
        let directory = TempDir::new("session-question-choice");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session = asking_session(&directory, &path);
        assert!(
            frame_text(&session)
                .contains("Unsaved changes from an earlier session were found for a.txt")
        );

        answer_record(&mut session, key);

        assert!(!asks(&session), "{key} ends the question");
        assert_eq!(session.buffer().to_string(), text, "{key}");
        assert_eq!(message(&session), report, "{key}");
        holds_texts(&directory, records);
    }
}

#[test]
fn escape_and_enter_answer_later() {
    for code in [KeyCode::Esc, KeyCode::Enter] {
        let directory = TempDir::new("session-question-default");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session = asking_session(&directory, &path);

        let _ = draw(&session);
        press_code(&mut session, code);

        assert_eq!(message(&session), KEPT);
        holds_texts(&directory, &["recovered\n"]);
    }
}

#[test]
fn discard_asks_about_the_next_record_and_later_stops() {
    let directory = TempDir::new("session-question-two");
    let path = crashed_file(&directory, &["newest\n", "older\n"]);
    let mut session = asking_session(&directory, &path);
    assert!(frame_text(&session).contains("Record 1 of 2, newest first"));

    answer_record(&mut session, 'd');
    holds_texts_of_any_name(&directory, &["older\n"]);
    assert!(asks(&session), "the older record asks next");
    assert!(frame_text(&session).contains("Record 2 of 2, newest first"));
    run_command_after_later(&mut session);
    assert!(
        !frame_text(&session).contains("Record "),
        "a new round counts the one record that is left"
    );
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "older\n");
    assert!(!asks(&session));
}

#[test]
fn a_failed_discard_reports_that_the_record_did_not_change() {
    let directory = TempDir::new("session-question-failed");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let records = directory.join("state/kvim/recovery");
    let writable = std::fs::metadata(&records)
        .expect("the recovery directory exists")
        .permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&records, read_only).expect("the test locks the directory");

    answer_record(&mut session, 'd');
    std::fs::set_permissions(&records, writable).expect("the test unlocks the directory");

    assert_eq!(
        message(&session),
        "cannot change the recovery record of a.txt; see :logs"
    );
    assert!(!asks(&session));
    holds_texts(&directory, &["recovered\n"]);
}

#[test]
fn restore_and_later_leave_the_other_records_unasked() {
    for key in ['r', 'l'] {
        let directory = TempDir::new("session-question-stop");
        let path = crashed_file(&directory, &["newest\n", "older\n"]);
        let mut session = asking_session(&directory, &path);

        answer_record(&mut session, key);

        assert!(!asks(&session), "{key}");
        holds_texts_of_any_name(&directory, &["newest\n", "older\n"]);
    }
}

#[test]
fn the_question_warns_about_a_changed_and_a_missing_file() {
    for (disk, first, second) in [
        (
            Some("newer\n"),
            "a.txt changed on disk after these changes were made.",
            "Restore replaces the buffer text; u brings the disk text back.",
        ),
        (
            None,
            "a.txt no longer exists on disk.",
            "Restore keeps the text in the buffer; :w creates the file again.",
        ),
    ] {
        let directory = TempDir::new("session-question-stale");
        let path = crashed_file(&directory, &["recovered\n"]);
        match disk {
            Some(text) => std::fs::write(&path, text).expect("the test changes the file"),
            None => std::fs::remove_file(&path).expect("the test removes the file"),
        }
        let session = asking_session(&directory, &path);

        let frame = frame_text(&session);
        assert!(frame.contains(first), "{frame}");
        assert!(frame.contains(second), "{frame}");
    }
}

#[test]
fn a_key_before_the_first_frame_decides_nothing() {
    let directory = TempDir::new("session-question-early");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    assert!(session.question_awaits_frame());

    key_before_the_frame(&mut session, 'd');
    run_recovery_work(&mut session);

    holds_texts(&directory, &["recovered\n"]);
    assert!(asks(&session), "the question stays open");
}

#[test]
fn a_buffer_asks_when_it_gets_the_focus() {
    let directory = TempDir::new("session-question-focus");
    let path = crashed_file(&directory, &["recovered\n"]);
    let other = directory.write("b.txt", "other\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(other);
    run_file_request(&mut session);
    let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
    // The focus leaves the window before its file arrives.
    session.open_path(path);
    move_focus(&mut session, Command::FocusWindowLeft);
    move_focus(&mut session, Command::FocusWindowUp);
    run_file_request(&mut session);
    assert_eq!(session.active_buffer().name(), "b.txt");
    assert!(!asks(&session), "a buffer without the focus does not ask");

    let _ = session.apply_command(Command::FocusWindowRight, None, None, NOW);
    let _ = session.apply_command(Command::FocusWindowDown, None, None, NOW);

    assert_eq!(session.active_buffer().name(), "a.txt");
    assert!(asks(&session));
}

#[test]
fn a_small_window_asks_on_the_message_row() {
    let directory = TempDir::new("session-question-line");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let _ = session.set_area(Rect::new(0, 0, 100, 6));
    let question = "Unsaved changes from an earlier session were found for a.txt: (r)estore, (d)iscard, (l)ater?";
    let frame = frame_text(&session);
    assert_eq!(frame.lines().last().map(str::trim_end), Some(question));

    // The line shows no focus, so motion keys choose nothing.
    press(&mut session, 'k');
    assert!(asks(&session));
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "recovered\n");
    assert_eq!(message(&session), RESTORED);
}

#[test]
fn a_small_editor_shows_each_question_completely() {
    const RECOVERY: &str = "Unsaved changes from an earlier session were found for a.txt: \
                            (r)estore, (d)iscard, (l)ater?";
    for (columns, rows) in [(30, 8), (20, 6)] {
        let size = format!("{columns}x{rows}");
        let directory = TempDir::new("session-question-recovery-small");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        resize(&mut session, columns, rows);
        session.open_path(path);
        run_file_request(&mut session);
        assert!(
            frame_letters(&session).contains(&letters(RECOVERY)),
            "{size}"
        );
        press(&mut session, 'l');
        run_recovery_work(&mut session);
        assert!(!frame_letters(&session).contains("(r)estore"), "{size}");
        holds_texts(&directory, &["recovered\n"]);

        let (directory, mut session) = asked_session("overwrite-small", "w");
        resize(&mut session, columns, rows);
        // The popup holds this short question at 30x8, and the rows hold it at
        // 20x6.
        assert!(
            frame_letters(&session).contains("Overwriteit?(y/n)")
                || frame_letters(&session).contains(&letters("Overwrite it? (y/n)")),
            "{size}"
        );
        press(&mut session, 'n');
        assert_eq!(read(&directory, "a.txt"), "changed outside\n", "{size}");
        assert_eq!(question(&session), "", "{size}");

        let (_directory, mut session) = hold_session("reload-small");
        type_an_edit(&mut session);
        resize(&mut session, columns, rows);
        run_command(&mut session, "e");
        let asked = question(&session);
        assert!(!asked.is_empty(), "{size}");
        let frame = frame_letters(&session);
        assert!(
            frame.contains(&letters(&format!("{asked} (y/n)")))
                || (frame.contains("Yes") && frame.contains("No")),
            "{size}: {frame}"
        );
    }
}

#[test]
fn an_editor_too_small_for_a_question_takes_no_key_until_it_grows() {
    let directory = TempDir::new("session-question-small");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    for (columns, rows) in [(10, 3), (1, 1), (0, 0)] {
        resize(&mut session, columns, rows);
        if rows > 1 {
            assert!(frame_letters(&session).contains(&letters(TOO_SMALL)));
        }
        for code in [
            KeyCode::Char('d'),
            KeyCode::Char('r'),
            KeyCode::Enter,
            KeyCode::Esc,
        ] {
            press_code(&mut session, code);
        }
        let _ = press_ctrl(&mut session, 'c');
        run_recovery_work(&mut session);
        holds_texts(&directory, &["recovered\n"]);
        assert!(session.confirmation.open.is_some(), "{columns}x{rows}");
    }

    resize(&mut session, 80, 24);
    answer_record(&mut session, 'r');
    assert_eq!(session.buffer().to_string(), "recovered\n");
}

#[test]
fn a_question_shows_over_the_picker() {
    let mut session = session(80, 24);
    type_keys(&mut session, " ff");
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);

    assert!(frame_text(&session).contains("Delete one entry"));
    press(&mut session, 'n');
    assert_eq!(question(&session), "");
}

#[test]
fn recover_asks_again_about_a_modified_buffer() {
    let directory = TempDir::new("session-question-recover");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    answer_record(&mut session, 'l');
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    run_command(&mut session, "recover");
    run_recovery_work(&mut session);
    // The own record and its lock are no record to ask about.
    assert!(!frame_text(&session).contains("another kvim"));
    assert!(!frame_text(&session).contains("Record 1 of"));
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "recovered\n");
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "Adisk\n");
}

#[test]
fn recover_without_a_record_reports_it() {
    let directory = TempDir::new("session-question-none");
    let path = directory.write("a.txt", "disk\n");
    let mut session = asking_session(&directory, &path);
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    run_command(&mut session, "rec");
    run_recovery_work(&mut session);

    assert_eq!(message(&session), NO_RECORD);
    assert!(!asks(&session));
    holds_texts(&directory, &["Adisk\n"]);
}

#[test]
fn an_answer_about_a_taken_or_missing_record_reports_it() {
    let directory = TempDir::new("session-question-taken");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut first = asking_session(&directory, &path);
    let mut second = asking_session(&directory, &path);
    let mut third = asking_session(&directory, &path);
    answer_record(&mut first, 'r');

    answer_record(&mut second, 'd');
    assert_eq!(
        message(&second),
        "the recovery record of a.txt belongs to a running kvim process"
    );

    run_command(&mut first, "q!");
    run_recovery_work(&mut first);
    answer_record(&mut third, 'r');
    assert_eq!(
        message(&third),
        "the recovery record of a.txt no longer exists"
    );
    assert_eq!(third.buffer().to_string(), "disk\n");
}

#[test]
fn only_the_editor_that_asks_keeps_the_candidate_from_its_host() {
    let directory = TempDir::new("session-question-host");
    let path = crashed_file(&directory, &["recovered\n"]);
    let announced = |session: &mut Session| {
        std::iter::from_fn(|| session.take_event())
            .any(|event| matches!(event.event, EditorEvent::RecoveryCandidate { .. }))
    };
    let mut asking = asking_session(&directory, &path);
    assert!(asks(&asking));
    assert!(!announced(&mut asking));
    drop(asking);

    let mut host = recovery_session(&directory, &path);
    assert!(!asks(&host), "a host that decides gets no second question");
    assert!(announced(&mut host));
    // `:recover` announces the record to the host again.
    run_command(&mut host, "recover");
    run_recovery_work(&mut host);
    assert!(announced(&mut host));
    assert!(!asks(&host));
}
