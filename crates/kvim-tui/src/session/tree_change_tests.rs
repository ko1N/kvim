//! Tests for the changes of the file tree as file operations of the session.
//!
//! A queued request that no test runs stands for an operation that has not
//! finished, so no test waits.

use std::path::Path;
use std::time::{Duration, SystemTime};

use kvim_language::FormatterFailure;
use kvim_runtime::{WatchBatch, WatchEvent, WatchKind};
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{FileRequest, WorkspaceRequest};
use tokio_util::sync::CancellationToken;

use crate::session::test_support::*;
use crate::session::{
    FileRequestFailure, RunState, Session, UnconfirmedWrite, WAIT_NOTICE_DELAY, test_root,
};

/// Creates a workspace of small files with the first one open.
fn workspace(names: &[&str]) -> (TempDir, Session) {
    let directory = TempDir::new("tree-change");
    for name in names {
        directory.write(name, &format!("{name}\n"));
    }
    let mut session = file_session(&directory.path);
    let _ = open_file(&mut session, directory.path.join(names[0]));
    run_reads(&mut session);
    (directory, session)
}

/// Runs every queued directory read.
fn run_reads(session: &mut Session) {
    while let Some(request) = session.take_workspace_request() {
        assert!(
            matches!(request, WorkspaceRequest::ReadDirectory { .. }),
            "a test takes each change itself: {request:?}"
        );
        let _ = session.apply_workspace_result(request.run());
    }
}

/// Shows the tree with the active file selected.
fn reveal(session: &mut Session) {
    press_ctrl(session, 'e');
    run_reads(session);
}

/// Renames the selected entry by a text before its extension.
fn rename(session: &mut Session, suffix: &str) {
    type_keys(session, "r");
    type_keys(session, suffix);
    press_code(session, KeyCode::Enter);
}

/// Takes the queued change, which the test finishes later or never.
fn take_change(session: &mut Session) -> WorkspaceRequest {
    let request = session
        .take_workspace_request()
        .expect("the change is queued");
    assert!(
        matches!(request, WorkspaceRequest::Mutate(_)),
        "{request:?}"
    );
    request
}

fn finish(session: &mut Session, request: WorkspaceRequest) {
    let _ = session.apply_workspace_result(request.run());
    run_reads(session);
}

fn take_write(session: &mut Session) -> FileRequest {
    refuse_language_requests(session);
    session.take_file_request().expect("one write is queued")
}

fn entries(directory: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&directory.path)
        .expect("the directory exists")
        .map(|entry| {
            let entry = entry.expect("the entry is readable");
            entry.file_name().to_string_lossy().into_owned()
        })
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn name_of(session: &Session) -> &str {
    session.active_buffer().name()
}

#[test]
fn a_change_waits_for_the_running_save_of_its_file() {
    for delete in [false, true] {
        let (directory, mut session) = workspace(&["a.txt"]);
        type_an_edit(&mut session);
        run_command(&mut session, "w");
        let write = take_write(&mut session);
        reveal(&mut session);

        if delete {
            // The buffer is modified until the save ends, so the delete must
            // not start before it.
            type_keys(&mut session, "d");
            answer(&mut session, "y");
        } else {
            rename(&mut session, "2");
        }
        assert!(session.take_workspace_request().is_none(), "{delete}");
        let _ = session.tick(WAIT_NOTICE_DELAY);
        assert_eq!(message(&session), "saving a.txt; Ctrl-C stops waiting");

        let _ = session.apply_file_result(write.run());
        let change = take_change(&mut session);
        finish(&mut session, change);

        if delete {
            assert_eq!(entries(&directory), Vec::<String>::new());
        } else {
            assert_eq!(entries(&directory), ["a2.txt"]);
            assert_eq!(read(&directory, "a2.txt"), "xa.txt\n");
            assert_eq!(name_of(&session), "a2.txt");
        }
    }
}

#[test]
fn a_change_waits_for_the_format_and_the_write_of_an_earlier_save() {
    let (directory, mut session) = workspace(&["flake.nix"]);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let format = session.take_format_request().expect("the save formats");
    reveal(&mut session);
    rename(&mut session, "2");
    assert!(session.take_workspace_request().is_none());

    let _ = session.apply_format_result(Err(FormatterFailure::NotInstalled));
    drop(format);
    run_file_request(&mut session);
    let change = take_change(&mut session);
    finish(&mut session, change);

    assert_eq!(entries(&directory), ["flake2.nix"]);
    assert_eq!(read(&directory, "flake2.nix"), "xflake.nix\n");
}

#[test]
fn input_waits_for_a_running_change_and_then_acts_on_its_result() {
    let (directory, mut session) = workspace(&["a.txt"]);
    reveal(&mut session);
    rename(&mut session, "2");
    let change = take_change(&mut session);

    // The keys leave the sidebar, edit, and save.
    press_ctrl(&mut session, 'h');
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    assert_eq!(session.buffer().to_string(), "a.txt\n");
    assert!(session.take_file_request().is_none());
    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(message(&session), "renaming a.txt; Ctrl-C stops waiting");

    finish(&mut session, change);
    run_held(&mut session);
    run_file_request(&mut session);

    assert_eq!(entries(&directory), ["a2.txt"]);
    assert_eq!(read(&directory, "a2.txt"), "xa.txt\n");
}

#[test]
fn a_save_waits_for_a_change_that_ctrl_c_released() {
    let (directory, mut session) = workspace(&["a.txt"]);
    reveal(&mut session);
    rename(&mut session, "2");
    let change = take_change(&mut session);
    type_keys(&mut session, "dd");
    press_ctrl(&mut session, 'c');
    assert_eq!(
        message(&session),
        "kvim stopped waiting; a.txt is still being renamed"
    );
    run_held(&mut session);

    press_ctrl(&mut session, 'h');
    type_an_edit(&mut session);
    assert_eq!(
        session.buffer().to_string(),
        "xa.txt\n",
        "the held keys are gone"
    );
    run_command(&mut session, "w");
    assert!(session.take_file_request().is_none());
    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(message(&session), "still renaming a.txt");

    finish(&mut session, change);
    run_file_request(&mut session);

    assert_eq!(entries(&directory), ["a2.txt"]);
    assert_eq!(read(&directory, "a2.txt"), "xa.txt\n");
}

#[test]
fn a_save_during_a_released_change_formats_after_it() {
    let (directory, mut session) = workspace(&["flake.nix"]);
    reveal(&mut session);
    rename(&mut session, "2");
    let change = take_change(&mut session);
    press_ctrl(&mut session, 'c');
    press_ctrl(&mut session, 'h');
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    assert!(
        session.take_format_request().is_none(),
        "no format runs yet"
    );

    finish(&mut session, change);
    assert!(session.take_format_request().is_some(), "the save formats");
    let _ = session.apply_format_result(Err(FormatterFailure::NotInstalled));
    run_file_request(&mut session);

    assert_eq!(entries(&directory), ["flake2.nix"]);
}

#[test]
fn a_change_follows_a_running_directory_read() {
    for refused in [false, true] {
        let (directory, mut session) = workspace(&["a.txt"]);
        reveal(&mut session);
        report_removal(&mut session, &directory.path.join("gone"));
        let read = session
            .take_workspace_request()
            .expect("the removal asks for a read");
        run_file_request(&mut session);

        rename(&mut session, "2");
        assert!(session.take_workspace_request().is_none());
        if refused {
            let _ = session.abandon_workspace_request(FileRequestFailure::Saturated);
        } else {
            let _ = session.apply_workspace_result(read.run());
        }
        let change = take_change(&mut session);
        finish(&mut session, change);

        assert_eq!(entries(&directory), ["a2.txt"], "{refused}");
    }
}

#[test]
fn ctrl_c_drops_a_change_that_still_waits() {
    let (directory, mut session) = workspace(&["a.txt"]);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = take_write(&mut session);
    reveal(&mut session);
    rename(&mut session, "2");

    press_ctrl(&mut session, 'c');
    let _ = session.apply_file_result(write.run());

    assert!(session.take_workspace_request().is_none());
    assert_eq!(entries(&directory), ["a.txt"]);
}

#[test]
fn ctrl_c_quits_when_a_released_change_holds_the_save_of_a_quit() {
    let (directory, mut session) = workspace(&["a.txt"]);
    reveal(&mut session);
    rename(&mut session, "2");
    let _hung = take_change(&mut session);
    press_ctrl(&mut session, 'c');

    press_ctrl(&mut session, 'h');
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    run_command(&mut session, "qa");
    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(
        message(&session),
        "renaming a.txt; Ctrl-C quits without waiting"
    );
    press_ctrl(&mut session, 'c');

    assert_eq!(session.run_state(), RunState::Finished);
    let path = directory.path.join("a.txt");
    let path = path.display();
    assert_eq!(
        reports(&session.take_unconfirmed_writes()),
        [
            format!("cannot confirm that {path} was renamed"),
            format!("{path} is not saved"),
        ]
    );
}

fn reports(writes: &[UnconfirmedWrite]) -> Vec<String> {
    writes.iter().filter_map(UnconfirmedWrite::report).collect()
}

#[test]
fn a_change_that_ran_at_the_end_reports_what_it_did_after_the_last_wait() {
    // Whether the entry is still there when the worker reaches it.
    for (key, verb, entry_stays) in [
        ("r", "renamed", true),
        ("r", "renamed", false),
        ("d", "deleted", true),
    ] {
        let (directory, mut session) = workspace(&["a.txt"]);
        reveal(&mut session);
        if key == "r" {
            rename(&mut session, "2");
        } else {
            type_keys(&mut session, "d");
            answer(&mut session, "y");
        }
        let change = take_change(&mut session);
        press_ctrl(&mut session, 'c');
        let path = directory.path.join("a.txt");

        // A termination signal ends the editor here.
        let writes = session.take_unconfirmed_writes();
        let path_text = path.display();
        assert_eq!(
            reports(&writes),
            [format!("cannot confirm that {path_text} was {verb}")]
        );
        if !entry_stays {
            std::fs::remove_file(&path).expect("the test removes it");
        }
        let _ = change.run();

        let expected = (!entry_stays).then(|| format!("{path_text} was not {verb}"));
        assert_eq!(reports(&writes), Vec::from_iter(expected), "{key}");
    }
}

#[test]
fn a_change_that_never_started_reports_that_it_did_not_happen() {
    for behind in ["save", "directory read", "question"] {
        let names: &[&str] = if behind == "question" {
            &["a.txt", "a2.txt"]
        } else {
            &["a.txt"]
        };
        let (directory, mut session) = workspace(names);
        reveal(&mut session);
        let path = directory.path.join("a.txt");
        let path = path.display();
        let mut expected = Vec::new();
        match behind {
            "save" => {
                press_ctrl(&mut session, 'h');
                type_an_edit(&mut session);
                run_command(&mut session, "w");
                let _hung = take_write(&mut session);
                press_ctrl(&mut session, 'l');
                expected.push(format!("cannot confirm the save of {path}"));
            }
            "directory read" => {
                report_removal(&mut session, &directory.path.join("gone"));
                let _hung = session.take_workspace_request();
                run_file_request(&mut session);
            }
            _ => {}
        }
        rename(&mut session, "2");
        if behind == "question" {
            let change = take_change(&mut session);
            finish(&mut session, change);
            show_question(&session);
            assert_eq!(question(&session), "Overwrite a2.txt");
        }
        expected.push(format!("{path} was not renamed"));

        assert_eq!(
            reports(&session.take_unconfirmed_writes()),
            expected,
            "{behind}"
        );
    }
}

#[test]
fn a_save_after_a_released_rename_over_its_file_asks_before_it_writes() {
    for checked_in_between in [false, true] {
        let (directory, mut session) = workspace(&["b.txt", "a.txt"]);
        // Both files have one size and one time, as two unpacked files can.
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        for name in ["a.txt", "b.txt"] {
            std::fs::File::options()
                .write(true)
                .open(directory.path.join(name))
                .and_then(|file| file.set_modified(time))
                .expect("the test file accepts a time");
        }
        let _ = open_file(&mut session, directory.path.join("a.txt"));
        // The buffer of `b.txt` reads the set time before the change starts.
        run_command(&mut session, "e!");
        run_file_request(&mut session);
        session.open_path(directory.path.join("b.txt"));
        run_command(&mut session, "e!");
        run_file_request(&mut session);
        reveal(&mut session);
        type_keys(&mut session, "ggr");
        press_code(&mut session, KeyCode::Backspace);
        type_keys(&mut session, "b");
        press_code(&mut session, KeyCode::Enter);
        let change = take_change(&mut session);
        finish(&mut session, change);
        answer(&mut session, "y");
        let change = take_change(&mut session);
        press_ctrl(&mut session, 'c');
        press_ctrl(&mut session, 'h');
        type_an_edit(&mut session);
        finish(&mut session, change);
        assert_eq!(
            message(&session),
            "b.txt changed on disk; the buffer keeps its unsaved changes"
        );
        if checked_in_between {
            let _ = report_watch_change(&mut session, &directory.path);
            run_file_request(&mut session);
        }

        run_command(&mut session, "w");
        run_file_request(&mut session);

        show_question(&session);
        assert_eq!(
            question(&session),
            "b.txt changed on disk. Overwrite it? (y/n)",
            "{checked_in_between}"
        );
        assert_eq!(read(&directory, "b.txt"), "a.txt\n");

        answer(&mut session, "y");
        run_file_request(&mut session);
        assert_eq!(read(&directory, "b.txt"), "xb.txt\n");
    }
}
#[test]
fn held_keys_never_answer_the_question_of_a_taken_destination() {
    let (directory, mut session) = workspace(&["a.txt", "a2.txt"]);
    reveal(&mut session);
    rename(&mut session, "2");
    let change = take_change(&mut session);
    type_keys(&mut session, "y");

    finish(&mut session, change);
    show_question(&session);
    run_held(&mut session);
    assert_eq!(question(&session), "Overwrite a2.txt");

    answer(&mut session, "y");
    let change = take_change(&mut session);
    finish(&mut session, change);
    assert_eq!(entries(&directory), ["a2.txt"]);
    assert_eq!(read(&directory, "a2.txt"), "a.txt\n");
}

/// Publishes the removal of one entry, so the tree reads its directory again.
fn report_removal(session: &mut Session, path: &Path) {
    let root = test_root(path.parent().expect("the entry has a parent").to_path_buf());
    let mut batch = WatchBatch::default();
    batch.push(
        &WatchEvent::new(root, path.to_path_buf(), WatchKind::Removed)
            .expect("the event lies below the session root"),
    );
    let _ = session.apply_watch_batch(&batch);
}

#[test]
fn a_prompt_or_a_question_refuses_an_entry_that_changed() {
    // Each replacement follows the prompt and precedes its acceptance.
    for (key, directory_takes_its_place) in [("r", false), ("r", true), ("d", false), ("d", true)] {
        for tree_refreshed in [true, false] {
            let (directory, mut session) = workspace(&["a.txt", "b.txt"]);
            reveal(&mut session);
            type_keys(&mut session, key);
            let path = directory.path.join("a.txt");
            std::fs::remove_file(&path).expect("the test removes it");
            if directory_takes_its_place {
                std::fs::create_dir(&path).expect("the test creates it");
            }
            if tree_refreshed {
                report_removal(&mut session, &path);
                run_file_request(&mut session);
                run_reads(&mut session);
            }

            if key == "r" {
                type_keys(&mut session, "2");
                press_code(&mut session, KeyCode::Enter);
            } else {
                answer(&mut session, "y");
            }

            let case = (key, directory_takes_its_place, tree_refreshed);
            if tree_refreshed {
                assert!(session.take_workspace_request().is_none(), "{case:?}");
                assert_eq!(message(&session), "the file tree no longer shows the entry");
            } else {
                let change = take_change(&mut session);
                finish(&mut session, change);
                let gone = if directory_takes_its_place {
                    "is another kind of entry now"
                } else {
                    "holds no entry"
                };
                let text = format!("{} {gone}", path.display());
                assert_eq!(message(&session), text, "{case:?}");
            }
            assert!(directory.path.join("b.txt").is_file(), "{case:?}");
            assert_eq!(
                path.is_dir(),
                directory_takes_its_place,
                "{case:?}: nothing changed"
            );
        }
    }
}

#[test]
fn a_move_over_an_open_file_leaves_one_buffer_for_the_path() {
    let (directory, mut session) = workspace(&["b.txt", "a.txt"]);
    let replaced = session.active();
    let moved = open_file(&mut session, directory.path.join("a.txt"));
    // One window keeps the file that the rename replaces.
    press_ctrl_code(&mut session, KeyCode::Enter);
    session.open_path(directory.path.join("b.txt"));
    press_ctrl(&mut session, 'h');
    reveal(&mut session);
    type_keys(&mut session, "gg");
    type_keys(&mut session, "r");
    press_code(&mut session, KeyCode::Backspace);
    type_keys(&mut session, "b");
    press_code(&mut session, KeyCode::Enter);
    let change = take_change(&mut session);
    finish(&mut session, change);
    answer(&mut session, "y");
    let change = take_change(&mut session);
    finish(&mut session, change);

    assert_eq!(entries(&directory), ["b.txt"]);
    assert!(session.buffers().get(replaced).is_none());
    assert!(session.buffers().get(moved).is_some());
    let windows = session.windows();
    for window in windows.window_ids() {
        assert_eq!(windows.buffer(window), Some(moved), "{window:?}");
    }
    assert_eq!(
        session.active_buffer().path(),
        Some(directory.path.join("b.txt").as_path())
    );
}

#[test]
fn a_picker_that_opened_from_the_tree_gives_the_keys_to_the_file() {
    let (directory, mut session) = workspace(&["a.txt", "b.txt"]);
    let _ = open_file(&mut session, directory.path.join("b.txt"));
    reveal(&mut session);
    type_keys(&mut session, " o");
    type_keys(&mut session, "a.txt");
    while let Some(request) = session.take_picker_request() {
        let _ = session.apply_picker_result(request.run(&CancellationToken::new()));
    }
    press_code(&mut session, KeyCode::Enter);

    assert_eq!(name_of(&session), "a.txt");
    type_an_edit(&mut session);
    assert_eq!(session.buffer().to_string(), "xa.txt\n");
}
