//! Tests for the input that waits behind a file operation.

use crate::session::types::FileRequestFailure;

use kvim_terminal::{PasteText, TerminalEvent};

use super::*;
use crate::session::held_input::{HELD_FILE_FULL_NOTE, HELD_INPUTS_MAX};
use crate::session::test_support::*;

#[test]
fn a_key_after_an_open_changes_the_new_file() {
    let (_directory, mut session) = hold_session("hold-open");
    let a = session.active();

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xbeta\n");
    assert_eq!(text_of(&session, a), "alpha\n");
}

#[test]
fn an_open_of_a_loaded_file_holds_nothing() {
    let (_directory, mut session) = hold_session("hold-loaded");

    run_command(&mut session, "e a.txt");
    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_failed_open_releases_the_held_keys() {
    let (directory, mut session) = hold_session("hold-failed-open");
    std::fs::write(directory.join("b.txt"), [0xff, 0xfe]).expect("the file is writable");

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_refused_file_submission_releases_the_held_keys() {
    let (_directory, mut session) = hold_session("hold-refused");

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session
        .take_file_request()
        .expect("the open needs one read");
    let _ = session.abandon_file_request(FileRequestFailure::Saturated);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_key_after_a_reload_changes_the_reloaded_text() {
    let (directory, mut session) = hold_session("hold-reload");
    directory.write("a.txt", "newer\n");

    run_command(&mut session, "e");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xnewer\n");
}

#[test]
fn a_key_after_write_quit_does_not_stop_the_close() {
    let (directory, mut session) = hold_session("hold-write-quit");
    type_an_edit(&mut session);

    run_command(&mut session, "wq");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn a_failed_write_quit_runs_the_held_keys_in_the_window() {
    let (directory, mut session) = hold_session("hold-failed-write-quit");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");

    // A read-only file is a failure that asks nothing.
    set_read_only(&directory, "a.txt");
    run_command(&mut session, "wq");
    type_keys(&mut session, "dd");
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(session.buffer().to_string(), "\n");
}

#[test]
fn a_key_waits_for_the_format_before_a_closing_save() {
    let (directory, _path, mut session) = opened_file("hold-format", "a.json", "{}\n");

    run_command(&mut session, "wq");
    refuse_language_requests(&mut session);
    let format = session
        .take_format_request()
        .expect("the save formats first");
    type_an_edit(&mut session);
    let _ = session.apply_format_result(format.publish(&clipboard_output("{ }\n")));
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.json"), "{ }\n");
}

#[test]
fn a_key_waits_for_a_closing_save_behind_a_background_check() {
    let (directory, mut session) = hold_session("hold-check");
    type_an_edit(&mut session);
    let _ = report_watch_change(&mut session, &directory.path);
    let check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "wq");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn a_key_waits_for_a_discard_behind_a_background_check() {
    let (directory, mut session, a, b) = two_files("hold-discard");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    let _ = session.switch_to(a);
    let _ = report_watch_change(&mut session, &directory.path);
    let check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "q!");
    run_command(&mut session, "e a.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(text_of(&session, a), "xalpha\n");
}

#[test]
fn a_plain_write_holds_nothing() {
    let (_directory, mut session) = hold_session("hold-write");

    run_command(&mut session, "w");
    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_background_check_holds_nothing() {
    let (directory, mut session) = hold_session("hold-watch");
    let _ = report_watch_change(&mut session, &directory.path);

    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_full_hold_behind_a_file_operation_names_that_operation() {
    let (_directory, mut session) = hold_session("hold-full");

    run_command(&mut session, "e b.txt");
    for _ in 0..=HELD_INPUTS_MAX {
        press(&mut session, 'l');
    }

    assert_eq!(message(&session), HELD_FILE_FULL_NOTE);
}

#[test]
fn held_pastes_never_pass_the_byte_limit_of_one_file() {
    let (_directory, mut session) = hold_session("hold-paste-sum");
    session.env.settings.files.large_file_bytes = 10;

    run_command(&mut session, "e b.txt");
    for text in ["123456", "abcdef"] {
        let paste = PasteText::new(text).expect("the paste is bounded");
        let _ = session.handle_event(TerminalEvent::Paste(paste), NOW);
    }

    assert_eq!(message(&session), HELD_FILE_FULL_NOTE);
    assert_eq!(session.hold.paste_bytes, 6, "the second paste was refused");
    run_file_request(&mut session);
    run_held(&mut session);
    assert_eq!(session.hold.paste_bytes, 0);
}
