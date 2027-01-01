//! Tests for the saves of the session.

use std::path::Path;

use ratatui::layout::Rect;

use kvim_input::Command;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{DurableOutcome, FileRequest, FileResult, RecoveryBaseline, SaveError};

use crate::session::test_root;
use crate::session::types::FileRequestFailure;

use super::*;
use crate::session::test_support::*;

#[test]
fn a_conflict_keeps_the_buffer_dirty_and_usable() {
    let directory = TempDir::new("session-conflict");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "two");
    press_code(&mut session, KeyCode::Esc);

    std::fs::write(&path, "another program wrote this\n").expect("the file is writable");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);

    assert_eq!(
        question(&session),
        "main.rs changed on disk. Overwrite it? (y/n)"
    );
    press(&mut session, 'n');
    assert_eq!(question(&session), "");
    assert!(
        session.take_file_request().is_none(),
        "the answer no writes nothing"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "another program wrote this\n",
        "a conflict never overwrites the file"
    );
    assert!(session.buffer().is_modified());

    // The buffer stays usable after the refused save.
    press(&mut session, 'o');
    type_keys(&mut session, "three");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "twoone\nthree\n");
}

#[cfg(unix)]
#[test]
fn a_confinement_failure_writes_nothing_and_keeps_the_live_buffer_dirty() {
    use std::os::unix::fs::symlink;

    let directory = TempDir::new("session-save-confinement");
    let path = directory.write("main.rs", "one\n");
    let replacement = directory.write("replacement.rs", "replacement\n");
    let mut session = file_session(&directory.path);
    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "edited ");
    press_code(&mut session, KeyCode::Esc);
    std::fs::remove_file(&path).expect("the target can be replaced");
    symlink("replacement.rs", &path).expect("the temporary directory supports links");

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);

    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().to_string(), "edited one\n");
    assert_eq!(
        std::fs::read_to_string(replacement).expect("the replacement remains readable"),
        "replacement\n"
    );
    assert!(
        std::fs::symlink_metadata(path)
            .expect("the link remains")
            .file_type()
            .is_symlink()
    );
}

#[test]
fn a_failed_save_keeps_the_buffer_usable() {
    let directory = TempDir::new("session-failure");
    let mut session = file_session(&directory.path);

    // The path holds no file yet, so the open starts a new empty buffer. Its
    // directory is missing, so no write can succeed.
    session.open_path(directory.join("missing").join("main.rs"));
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "text");
    press_code(&mut session, KeyCode::Esc);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().to_string(), "text\n");
}

#[test]
fn write_quit_keeps_a_newer_edit_when_the_save_result_is_stale() {
    let directory = TempDir::new("session-stale-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "saved ");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    refuse_language_requests(&mut session);
    let request = session
        .take_file_request()
        .expect("write-quit queued one save request");
    let result = request.run();

    edit_behind_save(&mut session, |session| {
        press(session, 'o');
        type_keys(session, "newer");
        press_code(session, KeyCode::Esc);
    });
    let _ = session.apply_file_result(result);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the saved snapshot reached disk"),
        "saved one\n"
    );
    assert_eq!(session.buffer().to_string(), "saved one\nnewer\n");
    assert!(session.buffer().is_modified());
    assert_eq!(session.run_state(), RunState::Running);
    assert!(message(&session).ends_with(" 1L, 10B written"));

    let checkpoint = session
        .take_recovery_checkpoint()
        .expect("the newer edit remains queued after the stale save");
    assert_eq!(
        written(&checkpoint).baseline(),
        &RecoveryBaseline::saved("saved one\n"),
        "recovery compares against the exact stale snapshot that reached disk"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the newer save reached disk"),
        "saved one\nnewer\n"
    );
    assert!(!session.buffer().is_modified());
}

#[test]
fn an_indeterminate_save_keeps_dirty_state_and_queues_reconciliation() {
    let (directory, path, mut session) =
        opened_file("session-save-indeterminate", "main.rs", "one\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    refuse_language_requests(&mut session);
    let request = session.take_file_request().expect("the save was queued");
    let FileRequest::Save(request) = request else {
        panic!("the request is a save");
    };
    let report = kvim_workspace::Indeterminate::new(
        SaveError::Write(std::io::Error::other("metadata failed")),
        Vec::new(),
        vec![path.clone()],
    );
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Indeterminate(report),
    });

    assert!(session.buffer().is_modified());
    assert!(
        matches!(
            session.take_workspace_request(),
            Some(kvim_workspace::WorkspaceRequest::ReadDirectory { .. })
        ),
        "tree reconciliation queued"
    );
    assert!(
        session.take_file_request().is_some(),
        "reload reconciliation queued"
    );
    let events = std::iter::from_fn(|| session.take_event()).collect::<Vec<_>>();
    assert!(events.iter().any(|published| matches!(
        published.event,
        crate::__private::EditorEvent::SaveReconciliationRequired { .. }
    )));
    assert!(!events.iter().any(|published| matches!(
        published.event,
        crate::__private::EditorEvent::FileWritten { .. }
    )));
    assert!(message(&session).contains("cannot prove the save"));
    drop(directory);
}

#[test]
fn a_partly_written_file_names_the_copy_of_its_old_text() {
    let (directory, path, mut session) = opened_file("session-partial-save", "main.rs", "one\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    refuse_language_requests(&mut session);
    let Some(FileRequest::Save(request)) = session.take_file_request() else {
        panic!("the request is a save");
    };
    let requested = request.target.as_path().to_path_buf();
    let backup = directory.path.join("main.rs~");
    let report = kvim_workspace::Indeterminate::new(
        SaveError::Partial {
            backup: backup.clone(),
            source: std::io::Error::other("the disk is full"),
        },
        Vec::new(),
        vec![path],
    );
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Indeterminate(report),
    });

    assert_eq!(
        message(&session),
        format!(
            "{} is only partly written; the old text is in {}",
            requested.display(),
            backup.display()
        )
    );
    assert!(session.buffer().is_modified());
}

#[test]
fn a_save_reports_the_cause_of_a_failed_undo_file_write() {
    let directory = TempDir::new("session-undo-warning");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    refuse_language_requests(&mut session);
    let request = session.take_file_request().expect("the save is queued");
    let mut result = request.run();
    let FileResult::Saved {
        outcome: DurableOutcome::Committed(saved),
        ..
    } = &mut result
    else {
        panic!("the save succeeds");
    };
    saved.undo_warning = Some(kvim_workspace::UndoFileError::Write {
        path: directory.path.join("state").join("main.kvu"),
        source: std::io::Error::other("the disk is full"),
    });

    let _ = session.apply_file_result(result);

    let shown = message(&session);
    assert!(shown.contains("written"), "{shown}");
    assert!(
        shown.contains("cannot write the undo file: the disk is full"),
        "{shown}"
    );
    assert!(!session.buffer().is_modified(), "the save itself stands");
}

#[test]
fn write_quit_keeps_an_undone_stale_save_dirty_and_open() {
    let directory = TempDir::new("session-undone-stale-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    refuse_language_requests(&mut session);
    let request = session
        .take_file_request()
        .expect("write-quit queued one save request");
    let result = request.run();
    let saved_revision = match &result {
        FileResult::Saved {
            outcome: DurableOutcome::Committed(saved),
            ..
        } => saved.revision,
        other => panic!("the save succeeds, got {other:?}"),
    };

    edit_behind_save(&mut session, |session| {
        press(session, 'i');
        type_keys(session, "y");
        press_code(session, KeyCode::Esc);
        press(session, 'u');
        press(session, 'u');
    });
    assert_eq!(session.buffer().to_string(), "one\n");
    assert!(
        !session.buffer().is_modified(),
        "the text history returned to its old saved position"
    );
    assert_ne!(session.buffer().revision(), saved_revision);

    let _ = session.apply_file_result(result);

    assert_eq!(
        std::fs::read_to_string(path).expect("the request snapshot reached disk"),
        "xone\n"
    );
    assert_eq!(session.buffer().to_string(), "one\n");
    assert!(session.active_buffer().is_modified());
    assert_eq!(session.run_state(), RunState::Running);
}

#[test]
fn save_all_buffers_writes_every_modified_buffer_from_one_command() {
    let directory = TempDir::new("session-save-all");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path.clone());
    modify_active_buffer(&mut session);
    let second = open_file(&mut session, second_path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    // The editor runs one file operation at a time, so the run queues one save
    // for each buffer, one after the other.
    run_file_request(&mut session);
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&first_path).expect("the first file exists"),
        "zone\n",
        "the run wrote the buffer that was not active"
    );
    assert_eq!(
        std::fs::read_to_string(&second_path).expect("the second file exists"),
        "ztwo\n"
    );
    assert_eq!(session.active(), second, "the run changed no active buffer");
    assert_eq!(message(&session), "2 buffers written");
    assert!(
        session.take_file_request().is_none(),
        "the complete run queues no further save"
    );
}

#[test]
fn save_all_buffers_never_writes_the_scratch_buffer() {
    let directory = TempDir::new("session-save-all-scratch");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    // A fresh session holds one scratch buffer, which no file backs.
    let scratch = session.active();
    modify_active_buffer(&mut session);
    let _loaded = open_file(&mut session, path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "zone\n"
    );
    assert_eq!(
        message(&session),
        "1 buffer written; 1 buffer holds no file name"
    );
    assert!(
        session
            .buffers()
            .get(scratch)
            .expect("the scratch buffer stays loaded")
            .is_modified(),
        "the scratch buffer holds no file name, so no save reached it"
    );
    assert!(
        session.take_file_request().is_none(),
        "the scratch buffer never blocks the run"
    );
}

#[test]
fn save_all_buffers_reports_no_modified_buffer_and_starts_no_file_operation() {
    let directory = TempDir::new("session-save-all-clean");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    let _loaded = open_file(&mut session, path);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);

    assert_eq!(message(&session), "no modified buffer to save");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Info)
    );
    assert!(
        session.take_file_request().is_none(),
        "a run without a buffer starts no file operation"
    );
}

#[test]
fn save_all_buffers_goes_on_past_a_failed_save() {
    let directory = TempDir::new("session-save-all-failure");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path.clone());
    modify_active_buffer(&mut session);
    let _second = open_file(&mut session, second_path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    let request = session
        .take_file_request()
        .expect("the run queued one save");
    let FileRequest::Save(request) = request else {
        panic!("the request is a save");
    };
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Unchanged(SaveError::ReadOnly),
    });

    run_file_request(&mut session);

    assert_eq!(
        message(&session),
        format!(
            "1 buffer written; cannot save: the file is read-only ({}); use :w! to write it",
            first_path.display()
        )
    );
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert_eq!(
        std::fs::read_to_string(&second_path).expect("the second file exists"),
        "ztwo\n",
        "the run wrote the later buffer"
    );
}

#[test]
fn a_save_starts_no_format_that_no_formatter_can_answer() {
    let directory = TempDir::new("session-format-absent");
    let plain = directory.write("notes.txt", "plain\n");
    let code = directory.write("code.rs", "fn code() {}\n");
    let mut session = file_session(&directory.path);

    // The scratch buffer holds no file name, so no adapter serves it and its
    // save asks nothing.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "a buffer without a file name starts no format query"
    );

    session.open_path(plain);
    run_file_request(&mut session);

    // No adapter owns the plain-text path, so no formatter can answer a
    // question about it.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "a buffer that no formatter serves starts no format query"
    );
    run_file_request(&mut session);
    assert!(
        message(&session).ends_with("written"),
        "the save reports its own result alone, and got {}",
        message(&session)
    );

    // The save changed no remembered state, so the toggle still reports the
    // missing formatter instead of a state.
    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "no formatter serves this buffer");

    // A buffer that one formatter serves keeps the question of its save.
    session.open_path(code);
    run_file_request(&mut session);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "a buffer that one formatter serves still formats before its save"
    );
    run_file_request(&mut session);
}

#[test]
fn a_save_during_a_background_check_runs_after_it() {
    for (command, running) in [("w", RunState::Running), ("wq", RunState::Finished)] {
        let (directory, _path, mut session) = opened_file("origin-wait", "a.txt", "one\n");
        mark(&mut session, "A");
        let _ = report_watch_change(&mut session, &directory.path);
        let check = session.take_file_request().expect("one check runs");

        run_command(&mut session, command);
        // A save that closes the window holds every later key instead.
        if command == "w" {
            run_command(&mut session, "w");
            assert_eq!(message(&session), "one file operation is already running");
        }
        assert!(session.take_file_request().is_none());

        let _ = session.apply_file_result(check.run());
        run_file_request(&mut session);

        assert_eq!(read(&directory, "a.txt"), "Aone\n");
        assert_eq!(session.run_state(), running);
    }
}

#[test]
fn a_save_that_waits_runs_after_an_abandoned_check() {
    let (directory, _path, mut session) = opened_file("origin-wait-abandoned", "a.txt", "one\n");
    mark(&mut session, "A");
    let _ = report_watch_change(&mut session, &directory.path);
    let _check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "w");
    let _ = session.abandon_file_request(FileRequestFailure::Cancelled);
    run_file_request(&mut session);

    assert_eq!(read(&directory, "a.txt"), "Aone\n");
}

#[test]
fn an_abandoned_save_ends_the_write_of_every_buffer() {
    let (directory, mut session, a, b) = two_files("origin-save-all");
    let _ = session.switch_to(a);
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    refuse_language_requests(&mut session);
    let _ = session.take_file_request().expect("the first write runs");
    let _ = session.abandon_file_request(FileRequestFailure::Cancelled);
    run_command(&mut session, "w");
    run_file_request(&mut session);

    assert!(session.take_file_request().is_none());
    assert_eq!(
        [read(&directory, "a.txt"), read(&directory, "b.txt")]
            .iter()
            .filter(|text| text.starts_with(['A', 'B']))
            .count(),
        1
    );
}

#[test]
fn a_format_that_shortens_a_searched_text_renders_the_next_frame() {
    let (_directory, _path, mut session) = opened_file(
        "session-format-search",
        "flake.nix",
        "{\n\n\n\n  needle = 1;\n}\n",
    );
    press(&mut session, '/');
    type_keys(&mut session, "needle");
    press_code(&mut session, KeyCode::Enter);
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let request = session
        .take_format_request()
        .expect("the save queued one formatter run");

    let _ = session.apply_format_result(request.publish(&clipboard_output("{ }\n")));

    // No input follows the answer before the next frame.
    let _ = draw(&session);
    assert_eq!(session.buffer().to_string(), "{ }\n");
    assert!(session.search.active.is_some());
    assert!(session.cursor().line().get() < session.buffer().line_count());
}

#[test]
fn a_write_to_a_path_copies_the_buffer_and_keeps_its_name() {
    // The command, the file that holds the buffer text after it, and whether
    // the buffer stays modified.
    for (command, file, modified) in [
        ("w c.txt", "c.txt", true),
        ("w with blank.txt", "with blank.txt", true),
        ("w ~x", "~x", true),
        ("w dir/c.txt", "dir/c.txt", true),
        ("w! b.txt", "b.txt", true),
        ("w! link.txt", "b.txt", true),
        // The own path, in any spelling that leads to it, is a plain save.
        ("w a.txt", "a.txt", false),
        ("w ./a.txt", "a.txt", false),
    ] {
        let (directory, mut session) = write_to_session("write-copy");
        let own = session.active_buffer().path().map(Path::to_path_buf);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert_eq!(read(&directory, file), "xalpha\n", "{command}");
        assert_eq!(session.active_buffer().path(), own.as_deref(), "{command}");
        assert_eq!(session.buffer().is_modified(), modified, "{command}");
        assert!(message(&session).contains("written"), "{command}");
    }
}

#[test]
fn a_write_to_a_path_that_cannot_take_it_writes_nothing() {
    for (command, refusal) in [
        (
            "w b.txt",
            "cannot save: the file exists; use :w! b.txt to overwrite it",
        ),
        (
            "w link.txt",
            "cannot save: the file exists; use :w! link.txt to overwrite it",
        ),
        ("w dir", "cannot save: the path is a directory (dir)"),
        ("w! dir", "cannot save: the path is a directory (dir)"),
        ("w zz/", "cannot save: the path is a directory (zz/)"),
        (
            "w no/c.txt",
            "cannot save: the file could not be written (no/c.txt)",
        ),
        (
            "w /c.txt",
            "cannot save: the path is outside the worktree (/c.txt)",
        ),
    ] {
        let (directory, mut session) = write_to_session("write-refused");

        run_command(&mut session, command);
        if session.message().is_none() {
            run_file_request(&mut session);
        }

        assert_eq!(message(&session), refusal, "{command}");
        assert_eq!(read(&directory, "a.txt"), "alpha\n", "{command}");
        assert_eq!(read(&directory, "b.txt"), "beta\n", "{command}");
        assert!(session.buffer().is_modified(), "{command}");
    }
}

#[test]
fn a_write_to_the_path_of_another_buffer_writes_nothing() {
    for command in ["w b.txt", "w! b.txt", "w! link.txt"] {
        let (directory, mut session) = write_to_session("write-loaded");
        run_command(&mut session, "e b.txt");
        run_file_request(&mut session);
        run_command(&mut session, "e a.txt");
        settle_saves(&mut session);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert!(
            message(&session).contains("the file is loaded in another buffer"),
            "{command}: {}",
            message(&session)
        );
        assert_eq!(read(&directory, "b.txt"), "beta\n", "{command}");
    }
}

#[test]
fn a_write_to_a_path_names_a_buffer_without_a_file() {
    let directory = TempDir::new("write-names");
    let mut session = file_session(&directory.path);
    type_an_edit(&mut session);

    run_command(&mut session, "w x.nix");
    // `settle_saves` would answer the language requests that this test reads.
    run_file_request(&mut session);
    let format = session
        .take_format_request()
        .expect("the new name has a formatter");
    let _ = session.apply_format_result(format.publish(&clipboard_output("x{ }\n")));
    run_file_request(&mut session);

    // The new name has a formatter, so the save formats first, as `:w` does.
    assert_eq!(read(&directory, "x.nix"), "x{ }\n");
    let path = directory.path.join("x.nix");
    assert_eq!(session.active_buffer().path(), Some(path.as_path()));
    assert!(!session.buffer().is_modified());
    // The language servers learn the document under its new name.
    let opened = std::iter::from_fn(|| session.take_language_request())
        .any(|request| request.path() == path);
    assert!(opened, "the named buffer reaches its language server");
}

#[test]
fn a_write_to_a_path_formats_the_own_file_and_no_copy() {
    for (command, file, text) in [
        ("w ./a.json", "a.json", "x{ }\n"),
        ("w c.json", "c.json", "x{}\n"),
    ] {
        let (directory, _path, mut session) = opened_file("write-format", "a.json", "{}\n");
        type_an_edit(&mut session);

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(read(&directory, file), text, "{command}");
    }
}

#[test]
fn a_missing_language_server_never_replaces_the_report_of_a_save() {
    let directory = TempDir::new("save-report");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut settings = EditorSettings::default();
    settings.files.format_on_save = false;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    session.open_path(path);
    let load = session.take_file_request().expect("the open loads");
    let _ = session.apply_file_result(load.run());
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = session.take_file_request().expect("the save writes");
    let _ = session.apply_file_result(write.run());
    let report = message(&session);
    assert!(report.ends_with("written"), "{report}");

    refuse_language_requests(&mut session);

    assert_eq!(message(&session), report);
    assert!(
        session
            .out
            .messages
            .log
            .snapshot()
            .contains("no language server serves this buffer")
    );
}

#[test]
fn a_file_above_the_earlier_bound_opens_edits_and_saves() {
    // The earlier file bound was 4 MiB. The threshold is 20 MiB (D-046).
    let line = "0123456789abcde\n";
    let text = line.repeat(5 * 1024 * 1024 / line.len());
    let (directory, path, mut session) = opened_file("save-whole-file", "whole.txt", &text);
    assert_eq!(session.buffer().logical_len_bytes(), text.len());

    type_an_edit(&mut session);
    run_command(&mut session, "w");
    settle_saves(&mut session);

    assert!(!session.buffer().is_modified());
    let saved = std::fs::read_to_string(&path).expect("the file is readable");
    assert!(saved == format!("x{text}"));
    drop(directory);
}
