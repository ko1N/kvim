//! Tests for the wait for slow work and for the `Ctrl-C` that stops it.
//!
//! A queued request that no test runs stands for an operation that never ends,
//! and the elapsed time of each event is the clock, so no test waits.

use std::path::PathBuf;
use std::time::Duration;

use kvim_input::Command;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{DurableOutcome, FileRequest, FileResult, SaveError};
use ratatui::layout::Rect;

use super::*;
use crate::embed::EditorAccess;
use crate::session::test_support::*;
use crate::session::waiting::{StoppedWork, WAIT_NOTICE_DELAY};
use crate::session::{ConfirmedAction, RunState, Session, UnconfirmedWrite, test_root};

/// The last moment before the notice of a wait that started at zero.
const BEFORE_NOTICE: Duration = Duration::from_millis(999);

/// The moment of the notice of a wait that started at zero.
const AT_NOTICE: Duration = WAIT_NOTICE_DELAY;

fn ctrl_c(session: &mut Session) {
    press_ctrl(session, 'c');
}

/// Creates a workspace of small files, with the first one open.
fn workspace(label: &str, names: &[&str]) -> (TempDir, Session) {
    let directory = TempDir::new(label);
    for name in names {
        directory.write(name, "one\n");
    }
    let mut session = file_session(&directory.path);
    let _ = open_file(&mut session, directory.path.join(names[0]));
    (directory, session)
}

/// Opens each name and leaves it with one unsaved character.
fn modify(session: &mut Session, directory: &TempDir, names: &[&str]) {
    for name in names {
        let path = directory.path.join(name);
        if session.active_buffer().path() != Some(path.as_path()) {
            // A loaded file opens without a read.
            session.open_path(path);
            if session
                .take_file_request()
                .map(|request| {
                    let _ = session.apply_file_result(request.run());
                })
                .is_none()
            {
                assert_eq!(session.active_buffer().name(), *name);
            }
        }
        type_an_edit(session);
    }
}

/// Takes the queued write, which the test then never finishes.
fn hang(session: &mut Session) -> FileRequest {
    refuse_language_requests(session);
    session
        .take_file_request()
        .expect("the transition queued one file request")
}

/// Takes the path of the queued write.
fn written_name(request: &FileRequest) -> String {
    match request {
        FileRequest::Save(save) => save.target.as_path().to_path_buf(),
        FileRequest::SaveAs(save) => save.path.as_path().to_path_buf(),
        FileRequest::Open(_) | FileRequest::Reload(_) => panic!("expected a write"),
    }
    .file_name()
    .expect("a written file has a name")
    .to_string_lossy()
    .into_owned()
}

fn unconfirmed(session: &mut Session) -> Vec<String> {
    session
        .take_unconfirmed_writes()
        .iter()
        .filter_map(UnconfirmedWrite::report)
        .collect()
}

#[test]
fn ctrl_c_stops_a_load_drops_the_held_keys_and_keeps_the_buffer() {
    for (line, stopped) in [
        ("e b.txt", "stopped opening b.txt"),
        ("e!", "stopped reading a.txt"),
    ] {
        let (_directory, mut session) = workspace("wait-load", &["a.txt", "b.txt"]);
        let a = session.active();

        run_command(&mut session, line);
        let _late = hang(&mut session);
        type_an_edit(&mut session);
        ctrl_c(&mut session);
        run_held(&mut session);

        assert_eq!(message(&session), stopped, "{line}");
        assert_eq!(session.active(), a, "{line}");
        assert_eq!(session.buffer().to_string(), "one\n", "{line}");
        assert_eq!(session.take_stopped_work(), [StoppedWork::File], "{line}");

        // The next load starts, so the stopped one holds nothing.
        run_command(&mut session, "e b.txt");
        run_file_request(&mut session);
        assert_eq!(session.active_buffer().name(), "b.txt", "{line}");
    }
}

#[test]
fn ctrl_c_stops_a_check_of_the_open_files_and_the_write_behind_it_runs() {
    for (line, finished) in [("w", RunState::Running), ("wq", RunState::Finished)] {
        let (directory, mut session) = workspace("wait-check", &["a.txt"]);
        type_an_edit(&mut session);
        let _ = report_watch_change(&mut session, &directory.path);
        let _late = hang(&mut session);

        run_command(&mut session, line);
        assert_eq!(session.run_state(), RunState::Running);
        ctrl_c(&mut session);

        assert_eq!(message(&session), "stopped checking the open files");
        run_file_request(&mut session);
        assert_eq!(read(&directory, "a.txt"), "xone\n", "{line}");
        assert_eq!(session.run_state(), finished, "{line}");
    }
}

#[test]
fn ctrl_c_ends_the_format_and_the_save_writes_the_unformatted_text() {
    // A formatting server, and an external formatter.
    for name in ["main.rs", "flake.nix"] {
        for (line, finished) in [("w", RunState::Running), ("wq", RunState::Finished)] {
            let (directory, mut session) = workspace("wait-format", &[name]);
            type_an_edit(&mut session);
            run_command(&mut session, line);
            assert!(session.take_file_request().is_none(), "{name} formats");

            ctrl_c(&mut session);
            run_file_request(&mut session);

            assert_eq!(read(&directory, name), "xone\n", "{name} {line}");
            assert_eq!(session.run_state(), finished, "{name} {line}");
            assert!(
                message(&session)
                    .starts_with("the format was stopped, so the file holds unformatted content"),
                "{name} {line}: {}",
                message(&session)
            );
            // The server format asks for no job of the driver.
            let stopped = session.take_stopped_work();
            assert_eq!(
                stopped.contains(&StoppedWork::Format),
                name == "flake.nix",
                "{name}"
            );
        }
    }
}

#[test]
fn ctrl_c_ends_the_clipboard_read_of_a_paste() {
    let mut session = yanked_session(&["alpha"]);
    let before = session.buffer().to_string();

    type_keys(&mut session, "p");
    let _read = session.take_clipboard_request().expect("the paste reads");
    type_keys(&mut session, "dd");
    let _ = session.tick(AT_NOTICE);
    assert_eq!(
        message(&session),
        "reading the clipboard; Ctrl-C stops waiting"
    );
    ctrl_c(&mut session);
    run_held(&mut session);

    assert_eq!(message(&session), "the paste was stopped");
    assert_eq!(session.buffer().to_string(), before);
    assert_eq!(session.take_stopped_work(), [StoppedWork::Clipboard]);
}

#[test]
fn ctrl_c_ends_the_wait_for_a_clipboard_write_after_its_notice() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "yy");
    let _write = session.take_clipboard_request().expect("the yank writes");

    let _ = session.tick(AT_NOTICE / 2);
    assert_ne!(
        message(&session),
        "writing the clipboard; Ctrl-C stops waiting"
    );
    let _ = session.tick(AT_NOTICE);
    assert_eq!(
        message(&session),
        "writing the clipboard; Ctrl-C stops waiting"
    );

    ctrl_c(&mut session);

    assert_eq!(message(&session), "the clipboard write was stopped");
    assert_eq!(session.take_stopped_work(), [StoppedWork::Clipboard]);
    assert!(session.take_clipboard_request().is_none());
}

#[test]
fn the_notice_of_a_paste_ends_with_the_answer() {
    let mut session = yanked_session(&["alpha"]);
    type_keys(&mut session, "p");
    let _read = session.take_clipboard_request().expect("the paste reads");
    let _ = session.tick(AT_NOTICE);

    let _ = session.apply_clipboard_result(Ok(clipboard_output("beta")));
    let _ = session.tick(AT_NOTICE);

    assert_ne!(
        message(&session),
        "reading the clipboard; Ctrl-C stops waiting"
    );
}

#[test]
fn ctrl_c_while_a_window_close_waits_keeps_the_window_and_the_write() {
    let (directory, mut session) = workspace("wait-release", &["a.txt"]);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let write = hang(&mut session);
    type_keys(&mut session, "dd");

    ctrl_c(&mut session);
    run_held(&mut session);

    assert_eq!(
        message(&session),
        "kvim stopped waiting; a.txt is still being saved"
    );
    assert_eq!(session.buffer().to_string(), "xone\n", "no held key ran");
    assert!(session.take_stopped_work().is_empty(), "the write goes on");

    // A later save waits behind the released write.
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    assert!(session.take_file_request().is_none());
    let _ = session.apply_file_result(write.run());
    assert_eq!(session.windows().window_count(), 2, "the close was dropped");
    run_file_request(&mut session);
    assert_eq!(read(&directory, "a.txt"), "xxone\n");
}

#[test]
fn ctrl_c_quits_at_once_when_only_a_save_holds_the_quit() {
    let in_recovery = "; kvim keeps your text for recovery";
    for (line, files) in [
        ("wq", &["a.txt"][..]),
        ("wqa", &["a.txt", "b.txt"][..]),
        ("qa!", &["a.txt"][..]),
    ] {
        let directory = TempDir::new("wait-quit");
        let path = directory.write("a.txt", "one\n");
        directory.write("b.txt", "one\n");
        let mut session = recovery_session(&directory, &path);
        modify(&mut session, &directory, files);
        run_recovery_work(&mut session);
        // `:qa!` waits for the save that runs.
        if line == "qa!" {
            run_command(&mut session, "w");
        }
        let first = if line == "qa!" {
            Some(hang(&mut session))
        } else {
            None
        };
        run_command(&mut session, line);
        let write = first.unwrap_or_else(|| hang(&mut session));
        let running = written_name(&write);

        ctrl_c(&mut session);

        assert_eq!(session.run_state(), RunState::Finished, "{line}");
        assert_eq!(session.take_stopped_work(), [StoppedWork::File], "{line}");
        let notes = unconfirmed(&mut session);
        assert_eq!(notes.len(), files.len(), "{line}: {notes:?}");
        for (note, file) in notes.iter().zip(files) {
            let path = directory.path.join(file);
            let expected = if *file == running {
                format!("cannot confirm the save of {}{in_recovery}", path.display())
            } else {
                format!("{} is not saved{in_recovery}", path.display())
            };
            assert_eq!(note, &expected, "{line}");
        }
        run_recovery_work(&mut session);
        holds_texts(&directory, &vec!["xone\n"; files.len()]);
    }
}

#[test]
fn a_buffer_that_the_quit_would_not_save_still_refuses_it() {
    // The files that hold changes, and the commands around the hanging write.
    for (files, before, after, blocker) in [
        // Another buffer stays modified.
        (&["b.txt", "a.txt"][..], None, "wq", "b.txt"),
        // The text changed after the write started.
        (&["a.txt"][..], Some("w"), "qa", "a.txt"),
        // The write goes to another file.
        (&["a.txt"][..], Some("w copy.txt"), "qa", "a.txt"),
    ] {
        let (directory, mut session) = workspace("wait-blocker", &["a.txt", "b.txt"]);
        modify(&mut session, &directory, files);
        let write = before.map(|line| {
            run_command(&mut session, line);
            hang(&mut session)
        });
        if before == Some("w") {
            type_an_edit(&mut session);
        }
        run_command(&mut session, after);
        let _write = write.unwrap_or_else(|| hang(&mut session));

        // The notice promises no quit that the key then refuses.
        let _ = session.tick(AT_NOTICE);
        assert!(
            message(&session).ends_with("Ctrl-C stops waiting"),
            "{after}: {}",
            message(&session)
        );
        ctrl_c(&mut session);

        assert_eq!(session.run_state(), RunState::Running, "{before:?} {after}");
        assert_eq!(session.active_buffer().name(), blocker, "{after}");
    }
}

#[test]
fn the_report_reads_what_the_write_did_after_the_editor_ended() {
    let (directory, mut session) = workspace("wait-backup", &["a.txt"]);
    let copy = directory.path.join("a.txt~");
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let write = hang(&mut session);
    ctrl_c(&mut session);
    let saves = session.take_unconfirmed_writes();
    let FileRequest::Save(request) = &write else {
        panic!("expected a save");
    };
    let unconfirmed = format!(
        "cannot confirm the save of {}",
        directory.path.join("a.txt").display()
    );
    assert_eq!(saves[0].report(), Some(unconfirmed.clone()));

    // The worker makes the copy of a write in place after the editor ended.
    request.notice.record_backup(copy.clone());
    assert_eq!(
        saves[0].report(),
        Some(format!(
            "{unconfirmed}; the old text is in {}",
            copy.display()
        ))
    );

    let _outcome = write.run();
    assert_eq!(saves[0].report(), None, "the write finished");
}

/// Begins the end of the editor as a host does after a termination signal, and
/// returns the reports after each queued request ran or was given up.
fn reports_at_the_end(session: &mut Session, finished: Option<FileRequest>) -> Vec<String> {
    let saves = session.take_unconfirmed_writes();
    if let Some(write) = finished {
        let _outcome = write.run();
    }
    saves.iter().filter_map(UnconfirmedWrite::report).collect()
}

#[test]
fn the_end_of_the_editor_names_each_requested_save_that_did_not_finish() {
    // The commands after the first hanging write, whether that write finishes,
    // and each reported file with whether it was running.
    for (before, after, finishes, expected) in [
        // Nothing was requested for the modified `b.txt`.
        (&["w"][..], &[][..], false, &[("a.txt", true)][..]),
        (&["w"], &[], true, &[]),
        (&["w copy.txt"], &[], false, &[("copy.txt", true)]),
        // `:qa!` discards, and it requests no further save.
        (&["w", "qa!"], &[], false, &[("a.txt", true)]),
        // A write of every modified buffer that did not reach `b.txt`.
        (&["wa"], &[], true, &[("b.txt", false)]),
        // `:wa` waits behind the running write.
        (&["w", "wa"], &[], true, &[("b.txt", false)]),
        (&["wa"], &[], false, &[("a.txt", true), ("b.txt", false)]),
    ] {
        let (directory, mut session) = workspace("wait-end", &["a.txt", "b.txt"]);
        modify(&mut session, &directory, &["b.txt", "a.txt"]);
        let mut write = None;
        for line in before.iter().chain(after) {
            run_command(&mut session, line);
            write = write.or_else(|| {
                refuse_language_requests(&mut session);
                session.take_file_request()
            });
        }

        let reports = reports_at_the_end(&mut session, write.filter(|_| finishes));

        let expected: Vec<String> = expected
            .iter()
            .map(|(name, running)| {
                let path = directory.path.join(name);
                if *running {
                    format!("cannot confirm the save of {}", path.display())
                } else {
                    format!("{} is not saved", path.display())
                }
            })
            .collect();
        assert_eq!(reports, expected, "{before:?} finishes {finishes}");
    }
}

#[test]
fn the_end_of_the_editor_names_a_save_that_still_formats_or_asks() {
    // A format before a save, and a question about a changed file.
    for (name, changed) in [("flake.nix", false), ("a.txt", true)] {
        let (directory, mut session) = workspace("wait-end-unstarted", &[name]);
        type_an_edit(&mut session);
        if changed {
            directory.write(name, "changed outside\n");
        }
        run_command(&mut session, "w");
        if changed {
            run_file_request(&mut session);
            assert!(!question(&session).is_empty());
        }

        let reports = reports_at_the_end(&mut session, None);

        let path = directory.path.join(name);
        assert_eq!(
            reports,
            [format!("{} is not saved", path.display())],
            "{name}"
        );
    }
}

#[test]
fn a_running_write_that_ends_without_writing_reads_as_not_saved() {
    let (directory, mut session) = workspace("wait-end-refused", &["a.txt"]);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = hang(&mut session);
    directory.write("a.txt", "changed outside\n");

    let reports = reports_at_the_end(&mut session, Some(write));

    let path = directory.path.join("a.txt");
    assert_eq!(reports, [format!("{} is not saved", path.display())]);
}

#[test]
fn the_end_of_the_editor_names_no_waiting_save_of_an_unchanged_buffer() {
    let (directory, mut session) = workspace("wait-end-unchanged", &["a.txt", "b.txt"]);
    session.open_path(directory.path.join("b.txt"));
    run_file_request(&mut session);
    modify(&mut session, &directory, &["a.txt"]);
    run_command(&mut session, "w");
    let _write = hang(&mut session);
    session.open_path(directory.path.join("b.txt"));
    run_command(&mut session, "wa");
    assert_eq!(
        session.files.waiting.writes.len(),
        1,
        "the write of all buffers waits"
    );

    let reports = reports_at_the_end(&mut session, None);

    assert_eq!(reports.len(), 1, "{reports:?}");
}

#[test]
fn the_end_of_the_editor_names_a_request_that_no_driver_took_as_not_saved() {
    let (directory, mut session) = workspace("wait-end-queued", &["a.txt"]);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    refuse_language_requests(&mut session);

    let reports = reports_at_the_end(&mut session, None);

    let path = directory.path.join("a.txt");
    assert_eq!(reports, [format!("{} is not saved", path.display())]);
}

#[test]
fn a_waiting_save_of_the_text_that_the_running_write_holds_counts_once() {
    for finishes in [true, false] {
        let (directory, mut session) = workspace("wait-end-covered", &["a.txt"]);
        session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
        type_an_edit(&mut session);
        run_command(&mut session, "wq");
        let first = hang(&mut session);
        ctrl_c(&mut session);
        run_command(&mut session, "w");

        let reports = reports_at_the_end(&mut session, finishes.then_some(first));

        let path = directory.path.join("a.txt");
        let expected: &[String] = &[format!("cannot confirm the save of {}", path.display())];
        assert_eq!(reports, if finishes { &[] } else { expected });
    }
}

#[test]
fn the_notice_of_a_wait_appears_after_one_second_and_ends_with_the_wait() {
    // The second name is the file that the save writes.
    for (split, lines, notice) in [
        (false, &["w"][..], "still saving a.txt"),
        (false, &["w copy.txt"][..], "still saving copy.txt"),
        (
            false,
            &["wq"][..],
            "saving a.txt; Ctrl-C quits without waiting",
        ),
        (
            false,
            &["wqa"][..],
            "saving a.txt; Ctrl-C quits without waiting",
        ),
        (
            false,
            &["w", "qa"][..],
            "saving a.txt; Ctrl-C quits without waiting",
        ),
        (true, &["wq"][..], "saving a.txt; Ctrl-C stops waiting"),
        (false, &["e!"][..], "reading a.txt; Ctrl-C stops waiting"),
        (
            false,
            &["e b.txt"][..],
            "opening b.txt; Ctrl-C stops waiting",
        ),
    ] {
        let (_directory, mut session) = workspace("wait-notice", &["a.txt", "b.txt"]);
        if split {
            session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
        }
        type_an_edit(&mut session);
        let mut running = None;
        for line in lines {
            run_command(&mut session, line);
            running = running.or_else(|| session.take_file_request());
        }
        let running = running.expect("one operation runs");

        let _ = session.tick(BEFORE_NOTICE);
        assert_ne!(message(&session), notice, "{lines:?}");
        assert_eq!(session.next_deadline(), Some(AT_NOTICE), "{lines:?}");
        let _ = session.tick(AT_NOTICE);
        assert_eq!(message(&session), notice, "{lines:?}");

        let _ = session.apply_file_result(running.run());
        let _ = session.tick(AT_NOTICE);
        assert_ne!(message(&session), notice, "{lines:?}");
    }
}

#[test]
fn the_notice_of_an_open_shows_how_far_the_load_is() {
    let (_directory, mut session) = workspace("wait-load-progress", &["a.txt", "b.txt"]);
    run_command(&mut session, "e b.txt");
    let running = session.take_file_request().expect("the open runs");
    let kvim_workspace::FileRequest::Open(open) = &running else {
        panic!("the command opens a file");
    };

    // The worker read 148 of 400 bytes when the notice appears.
    open.progress.record(148, 400);
    let _ = session.tick(AT_NOTICE);
    assert_eq!(
        message(&session),
        "opening b.txt 37 %; Ctrl-C stops waiting"
    );

    let _ = session.apply_file_result(running.run());
    assert_eq!(session.buffer().to_string(), "one\n");
}

#[test]
fn a_check_of_the_open_files_shows_a_notice_only_while_the_user_waits() {
    let (directory, mut session) = workspace("wait-check-notice", &["a.txt"]);
    type_an_edit(&mut session);
    let _ = report_watch_change(&mut session, &directory.path);
    let _late = hang(&mut session);
    // A key reads the message, so the notice could replace it.
    press(&mut session, 'j');
    let before = message(&session);
    let _ = session.tick(AT_NOTICE);
    assert_eq!(message(&session), before, "nothing waits for the check");

    run_command(&mut session, "w");
    let _ = session.tick(AT_NOTICE * 3);
    assert_eq!(
        message(&session),
        "checking the open files; Ctrl-C stops waiting"
    );

    // Insert mode keeps `Ctrl-C`, so the notice does not offer it.
    press(&mut session, 'i');
    let _ = session.tick(AT_NOTICE * 3);
    assert_eq!(message(&session), "checking the open files");
    ctrl_c(&mut session);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(session.take_stopped_work().is_empty());
}

#[test]
fn a_released_save_keeps_its_report_until_a_write_waits_behind_it() {
    let (_directory, mut session) = workspace("wait-released-notice", &["a.txt"]);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let _write = hang(&mut session);
    ctrl_c(&mut session);

    let _ = session.tick(AT_NOTICE);
    assert_eq!(
        message(&session),
        "kvim stopped waiting; a.txt is still being saved"
    );

    run_command(&mut session, "w");
    let _ = session.tick(AT_NOTICE * 2);
    assert_eq!(message(&session), "still saving a.txt");
}

#[test]
fn the_notice_of_a_wait_keeps_an_unread_error() {
    let (_directory, mut session) = workspace("wait-unread", &["a.txt"]);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let _write = hang(&mut session);
    session.set_message("boom", MessageLevel::Error);

    let _ = session.tick(AT_NOTICE);

    assert_eq!(message(&session), "boom");
}

#[test]
fn ctrl_c_stops_a_format_that_nothing_waits_for_only_in_normal_mode() {
    // The keys before `Ctrl-C`, and whether the format stops.
    for (keys, stops) in [
        ("", true),
        ("i", false),
        ("v", false),
        ("V", false),
        (":", false),
        ("/", false),
        ("d", false),
        ("3", false),
        ("g", false),
        ("\"", false),
        (" ff", false),
    ] {
        let (_directory, mut session) = workspace("wait-modes", &["flake.nix"]);
        type_an_edit(&mut session);
        run_command(&mut session, "w");
        type_keys(&mut session, keys);
        let _ = session.tick(AT_NOTICE);
        // An open prompt covers the message line, and it keeps the key anyway.
        let expected = if stops {
            "formatting flake.nix; Ctrl-C saves without the format"
        } else {
            "formatting flake.nix"
        };
        assert_eq!(message(&session), expected, "{keys:?}");

        ctrl_c(&mut session);

        assert_eq!(
            session.take_stopped_work().contains(&StoppedWork::Format),
            stops,
            "{keys:?}"
        );
        if keys == "i" || keys == "v" {
            assert_eq!(session.mode(), Mode::Normal, "the binding ran");
        }
    }
}

#[test]
fn ctrl_c_stops_a_format_in_every_mode_while_input_waits() {
    let (_directory, mut session) = workspace("wait-modes-close", &["flake.nix"]);
    type_an_edit(&mut session);
    press(&mut session, 'i');
    let _ = session.apply_command(Command::SaveBufferAndClose, None, None, NOW);
    let _ = session.tick(AT_NOTICE);
    assert_eq!(
        message(&session),
        "formatting flake.nix; Ctrl-C saves without the format"
    );

    ctrl_c(&mut session);

    assert_eq!(session.take_stopped_work(), [StoppedWork::Format]);
    run_file_request(&mut session);
    assert_eq!(session.run_state(), RunState::Finished);
}

/// Hangs a save of `a.txt` in a split, releases it with `Ctrl-C`, and then
/// queues a write to a named path and a closing save.
fn released_save_with_two_writes(label: &str) -> (TempDir, Session, FileRequest) {
    let (directory, mut session) = workspace(label, &["a.txt"]);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let first = hang(&mut session);
    ctrl_c(&mut session);
    type_an_edit(&mut session);
    run_command(&mut session, "w copy.txt");
    run_command(&mut session, "wq");
    (directory, session, first)
}

#[test]
fn ctrl_c_keeps_both_requested_writes() {
    let (directory, mut session, first) = released_save_with_two_writes("wait-two-writes");

    ctrl_c(&mut session);

    let _ = session.apply_file_result(first.run());
    run_file_request(&mut session);
    run_file_request(&mut session);
    assert_eq!(read(&directory, "copy.txt"), "xxone\n");
    assert_eq!(read(&directory, "a.txt"), "xxone\n");
    assert_eq!(session.windows().window_count(), 2, "no window closed");
    assert!(session.take_file_request().is_none());
}

#[test]
fn ctrl_c_drops_the_quit_of_a_write_that_waits() {
    let directory = TempDir::new("wait-queued-quit");
    let path = directory.write("a.txt", "one\n");
    let mut session = file_session(&directory.path);
    // A modified buffer without a name refuses the quit of the first `Ctrl-C`.
    type_an_edit(&mut session);
    let unnamed = session.active();
    let _ = open_file(&mut session, path);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let first = hang(&mut session);
    ctrl_c(&mut session);
    type_an_edit(&mut session);
    run_command(&mut session, "wqa");

    ctrl_c(&mut session);
    assert_eq!(session.active(), unnamed, "the quit was refused");
    // Without the change, nothing refuses the quit of the waiting write.
    press(&mut session, 'u');
    assert_eq!(
        session.buffer().to_string(),
        "\n",
        "no key waits for a quit"
    );
    let _ = session.apply_file_result(first.run());
    run_file_request(&mut session);

    assert_eq!(read(&directory, "a.txt"), "xxone\n");
    assert_eq!(session.run_state(), RunState::Running);
}

#[test]
fn a_third_closing_save_is_refused_and_a_write_of_all_keeps_a_named_path() {
    let (directory, mut session, first) = released_save_with_two_writes("wait-bound");
    ctrl_c(&mut session);

    run_command(&mut session, "wq");
    assert_eq!(message(&session), "one file operation is already running");
    run_command(&mut session, "wa");

    let _ = session.apply_file_result(first.run());
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
    assert_eq!(read(&directory, "copy.txt"), "xxone\n");
    assert_eq!(read(&directory, "a.txt"), "xxone\n");
}

#[test]
fn a_released_closing_save_of_another_buffer_still_formats() {
    let (directory, mut session) = workspace("wait-released-format", &["a.txt"]);
    directory.write("flake.nix", "one\n");
    let _ = open_file(&mut session, directory.path.join("flake.nix"));
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    type_an_edit(&mut session);
    session.open_path(directory.path.join("a.txt"));
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let first = hang(&mut session);
    session.open_path(directory.path.join("flake.nix"));
    run_command(&mut session, "wq");

    ctrl_c(&mut session);
    let _ = session.apply_file_result(first.run());

    assert!(session.take_format_request().is_some(), "the save formats");
    assert_eq!(session.windows().window_count(), 2, "no window closed");
}

/// Fails the queued write as a read-only file does.
fn fail_write(session: &mut Session) {
    let request = hang(session);
    let FileRequest::Save(save) = request else {
        panic!("expected a save");
    };
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: save.buffer,
        requested: save.target.clone().as_path().to_path_buf(),
        target: Some(save.target.clone()),
        outcome: DurableOutcome::Unchanged(SaveError::ReadOnly),
    });
}

#[test]
fn a_write_of_all_reports_every_buffer_that_it_did_not_write() {
    // The named files, how many of the first ones fail, whether an unnamed
    // buffer is modified, and the report around the first failure.
    for (names, failures, unnamed, before, after) in [
        (&["a", "b"][..], 1, false, "1 buffer written; ", ""),
        (
            &["a", "b", "c"],
            2,
            false,
            "1 buffer written; ",
            "; 1 more buffer not saved",
        ),
        (&["a", "b", "c"], 3, false, "", "; 2 more buffers not saved"),
        (
            &["a"],
            0,
            true,
            "1 buffer written; 1 buffer holds no file name",
            "",
        ),
        (&["a"], 1, true, "", "; 1 buffer holds no file name"),
        (&[], 0, true, "1 buffer holds no file name", ""),
    ] {
        for line in ["wa", "wqa"] {
            let directory = TempDir::new("wait-wa");
            let mut session = file_session(&directory.path);
            if unnamed {
                type_an_edit(&mut session);
            }
            for name in names {
                directory.write(name, "one\n");
                let _ = open_file(&mut session, directory.path.join(name));
                type_an_edit(&mut session);
            }

            run_command(&mut session, line);
            for write in 0..names.len() {
                if write < failures {
                    fail_write(&mut session);
                } else {
                    run_file_request(&mut session);
                }
            }

            let first = if failures > 0 {
                format!(
                    "cannot save: the file is read-only ({}); use :w! to write it",
                    directory.path.join(names[0]).display()
                )
            } else {
                String::new()
            };
            let report = format!("{before}{first}{after}");
            // A refused quit reports the blocking buffer unless a write failed.
            assert_eq!(message(&session), report, "{line} {names:?}");
            assert_eq!(session.run_state(), RunState::Running, "{line} {names:?}");
        }
    }
}

#[test]
fn a_write_of_all_counts_a_save_that_cannot_start() {
    type Case<'a> = (fn(&mut Session), &'a str);
    let cases: [Case<'_>; 1] = [(
        |session| session.env.access = EditorAccess::ViewOnly,
        "1 buffer written; cannot save: ",
    )];
    for (refuse, report) in cases {
        let (directory, mut session) = workspace("wait-wa-refused", &["a", "b", "c"]);
        modify(&mut session, &directory, &["a", "b", "c"]);
        run_command(&mut session, "wa");
        let first = hang(&mut session);
        refuse(&mut session);

        let _ = session.apply_file_result(first.run());

        assert!(
            message(&session).starts_with(report),
            "{}",
            message(&session)
        );
        assert!(
            message(&session).ends_with("; 1 more buffer not saved"),
            "{}",
            message(&session)
        );
    }
}

#[test]
fn ctrl_c_changes_nothing_while_nothing_waits_and_leaves_a_question_its_key() {
    let (directory, mut session) = workspace("wait-nothing", &["a.txt"]);
    let before = message(&session);
    let redraw = session.stop_waiting(NOW);
    assert_eq!(redraw.request(), None);
    assert!(session.take_stopped_work().is_empty());
    assert_eq!(message(&session), before);

    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "wq");
    run_file_request(&mut session);
    assert!(!question(&session).is_empty());

    ctrl_c(&mut session);

    assert_eq!(question(&session), "", "`Ctrl-C` answered the question");
    assert!(session.take_stopped_work().is_empty());
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
    assert_eq!(session.run_state(), RunState::Running);

    // A question also keeps the key from the save behind it.
    let (_directory, mut session) = workspace("wait-question", &["a.txt"]);
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let _write = hang(&mut session);
    let buffer = session.active();
    let _ = session.open_confirmation("Discard?", ConfirmedAction::DiscardOnReload { buffer });

    ctrl_c(&mut session);

    assert_eq!(question(&session), "");
    assert_eq!(session.run_state(), RunState::Running);
    assert!(session.take_stopped_work().is_empty(), "the write goes on");
}

#[test]
fn a_stopped_load_leaves_the_next_path_alone() {
    let (_directory, mut session) = workspace("wait-host-stop", &["a.txt"]);
    let _ = session.open_path(PathBuf::from("b.txt"));
    let _late = hang(&mut session);

    let _ = session.stop_waiting(NOW);

    assert_eq!(message(&session), "stopped opening b.txt");
}

#[test]
fn the_report_promises_no_recovery_that_no_record_holds() {
    let directory = TempDir::new("wait-unprotected");
    let path = directory.write("a.txt", "one\n");
    let mut settings = EditorSettings::default();
    settings.files.recovery_enabled = false;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    )
    .with_state_directory(directory.join("state"));
    let _ = open_file(&mut session, path.clone());
    type_an_edit(&mut session);
    run_command(&mut session, "wq");
    let _write = hang(&mut session);

    ctrl_c(&mut session);

    assert_eq!(
        unconfirmed(&mut session),
        [format!("cannot confirm the save of {}", path.display())]
    );
}

#[test]
fn an_open_during_a_background_check_runs_after_it() {
    let (directory, mut session) = hold_session("wait-check-open");
    let a = session.active();
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xbeta\n");
    assert_eq!(text_of(&session, a), "alpha\n");
}

#[test]
fn a_reload_during_a_background_check_runs_after_it() {
    let (directory, mut session) = hold_session("wait-check-reload");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "e!");
    type_keys(&mut session, "Ay");
    press_code(&mut session, KeyCode::Esc);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alphay\n");
}

#[test]
fn an_open_during_a_plain_write_runs_after_it() {
    let (directory, mut session) = hold_session("wait-write-open");
    let write = running_write(&mut session);

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(write.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    assert_eq!(session.buffer().to_string(), "xbeta\n");
}

#[test]
fn a_write_quit_during_a_plain_write_runs_after_it() {
    let (_directory, mut session) = hold_session("wait-write-quit");
    let write = running_write(&mut session);

    run_command(&mut session, "wq");
    let _ = session.apply_file_result(write.run());
    run_file_request(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_plain_write_behind_a_check_runs_before_a_later_open() {
    let (directory, mut session) = hold_session("wait-write-then-open");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "w");
    run_command(&mut session, "e b.txt");
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "beta\n");
}

#[test]
fn a_failed_operation_still_starts_the_waiting_open() {
    let (_directory, mut session) = hold_session("wait-failed");
    let write = running_write(&mut session);

    run_command(&mut session, "e b.txt");
    drop(write);
    let _ = session.abandon_file_request(FileRequestFailure::Timeout);
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "beta\n");
}

#[test]
fn a_write_of_all_buffers_finishes_before_the_waiting_open() {
    let (directory, mut session, _a, b) = two_files("wait-write-all");
    directory.write("c.txt", "gamma\n");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    type_keys(&mut session, " wa");
    run_command(&mut session, "e c.txt");
    run_file_request(&mut session);
    run_file_request(&mut session);
    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");
    assert_eq!(read(&directory, "b.txt"), "Bbeta\n");
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "gamma\n");
}

#[test]
fn a_write_of_all_buffers_waits_for_a_running_write() {
    let (directory, mut session, _a, b) = two_files("wait-all-behind-write");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "w");
    type_keys(&mut session, " wa");
    run_file_request(&mut session);
    run_file_request(&mut session);

    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");
    assert_eq!(read(&directory, "b.txt"), "Bbeta\n");
}

#[test]
fn a_write_quit_waits_for_the_format_of_an_earlier_write() {
    let (directory, _path, mut session) = opened_file("wait-format", "a.json", "{}\n");

    run_command(&mut session, "w");
    refuse_language_requests(&mut session);
    let first = session
        .take_format_request()
        .expect("the write formats first");
    run_command(&mut session, "wq");
    let _ = session.apply_format_result(first.publish(&clipboard_output("{ }\n")));
    run_file_request(&mut session);
    let second = session
        .take_format_request()
        .expect("the closing save formats after the write");
    let _ = session.apply_format_result(second.publish(&clipboard_output("{  }\n")));
    run_file_request(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.json"), "{  }\n");
}

#[test]
fn a_discarding_reload_waits_for_an_earlier_write() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-reload-bang", format);

        run_command(&mut file.session, "e!");
        press(&mut file.session, 'i');
        press(&mut file.session, 'y');
        settle_saves(&mut file.session);

        assert_eq!(file.disk(), file.saved, "{format:?}");
        let text = file.session.buffer().to_string();
        assert_eq!(text.replacen('y', "", 1), file.saved, "{format:?}");
    }
}

#[test]
fn a_plain_reload_after_a_write_asks_nothing() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-reload", format);

        run_command(&mut file.session, "e");
        assert_eq!(question(&file.session), "", "{format:?}");
        settle_saves(&mut file.session);

        assert_eq!(question(&file.session), "", "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
        assert_eq!(file.session.buffer().to_string(), file.saved, "{format:?}");
    }
}

#[test]
fn a_quit_after_a_write_ends_the_editor_with_the_file_saved_now() {
    for format in BOTH_SAVES {
        for command in ["q", "qa"] {
            let mut file = saved_now("after-write-quit", format);

            run_command(&mut file.session, command);
            settle_saves(&mut file.session);

            assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
            assert_eq!(file.disk(), file.saved, "{format:?} {command}");
        }
    }
}

#[test]
fn a_discarding_quit_after_a_write_keeps_the_write() {
    for format in BOTH_SAVES {
        for command in ["q!", "qa!"] {
            let mut file = saved_now("after-write-quit-bang", format);

            run_command(&mut file.session, command);
            assert_eq!(file.session.run_state(), RunState::Running, "{format:?}");
            settle_saves(&mut file.session);

            assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
            assert_eq!(file.disk(), file.saved, "{format:?} {command}");
        }
    }
}

#[test]
fn the_window_close_key_after_a_write_waits_for_it() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-close-key", format);

        press_ctrl(&mut file.session, 'q');
        settle_saves(&mut file.session);

        assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
    }
}

#[test]
fn an_unload_after_a_write_waits_for_it() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-unload", format);
        let buffer = file.session.active();

        type_keys(&mut file.session, " x");
        settle_saves(&mut file.session);

        assert!(file.session.buffers().get(buffer).is_none(), "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
    }
}

#[test]
fn a_quit_behind_a_waiting_write_waits_for_it() {
    let (directory, mut session) = hold_session("after-waiting-write");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "w");
    run_command(&mut session, "qa!");
    assert_eq!(session.run_state(), RunState::Running);
    let _ = session.apply_file_result(check.run());
    settle_saves(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

/// A read-only file makes the save fail.
#[test]
fn a_quit_after_a_failed_write_follows_the_quit_rules() {
    for (command, state) in [("q", RunState::Running), ("q!", RunState::Finished)] {
        let (directory, mut session) = hold_session("after-failed-write");
        type_an_edit(&mut session);
        set_read_only(&directory, "a.txt");
        run_command(&mut session, "w");

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{command}");
        assert_eq!(read(&directory, "a.txt"), "alpha\n");
        if state == RunState::Running {
            assert_eq!(
                message(&session),
                "a.txt holds unsaved changes; save it with :w or discard it with :q!"
            );
        }
    }
}

#[test]
fn a_waiting_close_of_a_window_that_is_gone_closes_nothing() {
    let mut file = saved_now("after-write-gone-window", Save::Plain);
    let _ = file
        .session
        .apply_command(Command::SplitAdaptive, None, None, NOW);
    // The split waits for nothing, so the close names the new window.
    press_ctrl(&mut file.session, 'q');
    assert_eq!(file.session.windows.window_count(), 2, "the close waits");
    let _ = file.session.windows.apply(Command::CloseWindow);
    file.session.follow_focused_window();

    settle_saves(&mut file.session);

    assert_eq!(file.session.windows.window_count(), 1);
    assert_eq!(file.session.run_state(), RunState::Running);
}

#[test]
fn a_close_that_no_save_affects_runs_at_once() {
    let mut file = saved_now("after-write-unaffected", Save::Plain);
    let other = file.directory.write("b.txt", "beta\n");
    let write = file.session.take_file_request().expect("one write runs");
    let _ = file
        .session
        .apply_command(Command::SplitAdaptive, None, None, NOW);
    let scratch = kvim_workspace::FileBuffer::scratch();
    let scratch = file.session.buffers.insert(scratch).expect("one free slot");
    let _ = file.session.switch_to(scratch);

    press_ctrl(&mut file.session, 'q');

    assert_eq!(file.session.windows.window_count(), 1);
    drop((write, other));
}

#[test]
fn an_open_after_a_write_keeps_the_write_in_every_order() {
    for format_first in [true, false] {
        let mut file = saved_now("after-write-open", Save::Formatted);
        file.directory.write("b.txt", "beta\n");
        refuse_language_requests(&mut file.session);
        let format = file.session.take_format_request().expect("it formats");

        run_command(&mut file.session, "e b.txt");
        let output = clipboard_output("x{ }\n");
        if format_first {
            let _ = file.session.apply_format_result(format.publish(&output));
            settle_saves(&mut file.session);
        } else {
            run_file_request(&mut file.session);
            let _ = file.session.apply_format_result(format.publish(&output));
            settle_saves(&mut file.session);
        }

        assert_eq!(file.disk(), file.saved, "{format_first}");
        assert_eq!(file.session.buffer().to_string(), "beta\n");
    }
    let mut file = saved_now("after-write-open-plain", Save::Plain);
    file.directory.write("b.txt", "beta\n");
    run_command(&mut file.session, "e b.txt");
    settle_saves(&mut file.session);
    assert_eq!(file.disk(), file.saved);
    assert_eq!(file.session.buffer().to_string(), "beta\n");
}

#[test]
fn a_format_that_ends_during_another_write_still_saves() {
    let (directory, _path, mut session) = opened_file("after-format-busy", "a.json", "{}\n");
    let json = session.active();
    let other = directory.write("b.txt", "beta\n");
    let _ = open_file(&mut session, other);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = session.take_file_request().expect("the write of b runs");
    let _ = session.switch_to(json);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    refuse_language_requests(&mut session);
    let format = session.take_format_request().expect("a formats first");

    let output = clipboard_output("x{ }\n");
    let _ = session.apply_format_result(format.publish(&output));
    let _ = session.apply_file_result(write.run());
    settle_saves(&mut session);

    assert_eq!(read(&directory, "a.json"), "x{ }\n");
    assert_eq!(read(&directory, "b.txt"), "xbeta\n");
}
