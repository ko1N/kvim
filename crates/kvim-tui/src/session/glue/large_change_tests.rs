//! Session tests for the outside change of a large file: the four rows of the
//! table of `docs/large-files.md`.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use kvim_core::PAGE_BYTES;
use kvim_workspace::ExternalChange;
use kvim_workspace::temp::TempDir;

use super::*;
use crate::changes::ChangeKind;
use crate::session::glue::large_file::tests::{LONG_LINES, numbered, open_large, run_large_work};
use crate::session::large_file::{LARGE_READ_ONLY_NOTE, LoadState};
use crate::session::test_support::*;

const LINES: usize = 3 * PAGE_BYTES / 10;

fn opened() -> (TempDir, PathBuf, Session) {
    let (directory, mut session) = open_large(numbered(LINES).as_bytes());
    run_large_work(&mut session, usize::MAX);
    let path = directory.path.join("large.txt");
    (directory, path, session)
}

fn check(session: &mut Session, directory: &TempDir) {
    run_watch_reload(session, &directory.path);
    run_large_work(session, usize::MAX);
}

fn append(path: &PathBuf, text: &str) {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("the file exists");
    file.write_all(text.as_bytes())
        .expect("the file takes the text");
}

fn first_line(session: &Session) -> String {
    let buffer = session.buffer();
    buffer
        .line_text(buffer.line_index(0).expect("every buffer holds line zero"))
        .expect("the first page is resident")
}

fn runs(session: &Session) -> Vec<(usize, usize, ChangeKind)> {
    session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .iter()
        .map(|range| (range.first(), range.end(), range.kind()))
        .collect()
}

fn load(session: &Session) -> Option<LoadState> {
    session.large.load(session.active())
}

#[test]
fn a_file_that_grows_adds_incoming_lines_to_a_clean_buffer() {
    let (directory, path, mut session) = opened();
    let generation = session.buffer().revision().generation();
    append(&path, "new one\nnew two\n");

    check(&mut session, &directory);
    assert_eq!(load(&session), Some(LoadState::Complete));
    assert_eq!(session.buffer().line_count(), LINES + 2);
    assert!(!session.buffer().is_modified());
    assert_eq!(external(&session), None);
    // The growth is no reload: the text keeps its generation and its history.
    assert_eq!(session.buffer().revision().generation(), generation);
    assert_eq!(runs(&session), [(LINES, LINES + 2, ChangeKind::Incoming)]);

    // The buffer recorded the new size, so the next check finds no change.
    check(&mut session, &directory);
    assert_eq!(session.buffer().line_count(), LINES + 2);
    // A second growth continues the first one.
    append(&path, "new three\n");
    check(&mut session, &directory);
    assert_eq!(session.buffer().line_count(), LINES + 3);
}

#[test]
fn a_growth_keeps_the_unsaved_changes() {
    let (directory, path, mut session) = opened();
    type_keys(&mut session, "dd");
    append(&path, "new one\n");

    check(&mut session, &directory);
    assert_eq!(session.buffer().line_count(), LINES);
    assert_eq!(first_line(&session), "000000001");
    assert!(session.buffer().is_modified());
    assert_eq!(external(&session), None);
    // The undo step of the user still works behind the growth.
    press(&mut session, 'u');
    assert_eq!(session.buffer().line_count(), LINES + 1);
    assert_eq!(first_line(&session), "000000000");
}

#[test]
fn a_replaced_file_reloads_a_clean_buffer_and_keeps_the_view_line() {
    let (directory, path, mut session) = opened();
    type_keys(&mut session, "5j");
    let replacement = directory.path.join("next.txt");
    fs::write(&replacement, numbered(LINES + 7)).expect("the directory takes the file");
    fs::rename(&replacement, &path).expect("the rename replaces the file");

    check(&mut session, &directory);
    assert!(session.buffer().is_large());
    assert_eq!(load(&session), Some(LoadState::Complete));
    assert_eq!(session.buffer().line_count(), LINES + 7);
    assert_eq!(session.cursor().line().get(), 5);
    assert!(!session.buffer().is_modified());
    assert_eq!(external(&session), None);
}

#[test]
fn a_replaced_file_marks_a_buffer_with_changes_and_its_text_stays_correct() {
    let (directory, path, mut session) = opened();
    type_keys(&mut session, "dd");
    let replacement = directory.path.join("next.txt");
    fs::write(&replacement, "other\n").expect("the directory takes the file");
    fs::rename(&replacement, &path).expect("the rename replaces the file");

    check(&mut session, &directory);
    assert_eq!(external(&session), Some(ExternalChange::Changed));
    assert!(session.buffer().is_modified());
    // The open file still holds the old bytes.
    session.large.clear_pages(session.active());
    run_large_work(&mut session, 0);
    assert_eq!(first_line(&session), "000000001");
    assert_eq!(session.buffer().line_count(), LINES - 1);
    // The buffer stays editable, and `:w` asks (D-009).
    type_keys(&mut session, "dd");
    assert_eq!(first_line(&session), "000000002");
}

/// Writes other bytes of the same length over the start of the file.
fn change_in_place(path: &PathBuf) {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("the file exists");
    file.write_all(b"changed!!\n")
        .expect("the file takes the bytes");
}

#[test]
fn a_file_that_changed_in_place_reloads_a_clean_buffer() {
    let (directory, path, mut session) = opened();
    change_in_place(&path);

    check(&mut session, &directory);
    assert_eq!(first_line(&session), "changed!!");
    assert_eq!(session.buffer().line_count(), LINES);
    assert_eq!(external(&session), None);
}

#[test]
fn a_changed_page_under_unsaved_changes_makes_the_buffer_read_only() {
    let (directory, path, mut session) = opened();
    type_keys(&mut session, "jdd");
    change_in_place(&path);

    check(&mut session, &directory);
    assert_eq!(external(&session), Some(ExternalChange::Changed));
    assert!(
        message(&session).contains("read-only"),
        "{}",
        message(&session)
    );
    // The resident text stays, and no edit and no save changes anything.
    assert_eq!(first_line(&session), "000000000");
    type_keys(&mut session, "dd");
    assert_eq!(message(&session), LARGE_READ_ONLY_NOTE);
    assert_eq!(session.buffer().line_count(), LINES - 1);
    run_command(&mut session, "w");
    assert!(session.take_file_request().is_none());
    assert_eq!(
        fs::metadata(&path).expect("the file exists").len(),
        (LINES * 10) as u64
    );
}

#[test]
fn a_shortened_file_gives_no_wrong_text() {
    let (directory, path, mut session) = opened();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("the file exists")
        .set_len(PAGE_BYTES as u64)
        .expect("the file shrinks");

    // A view of the missing part reads no page: the read is short, and the
    // check that follows names the change.
    session.large.clear_pages(session.active());
    run_command(&mut session, &format!("{}", LINES - 5));
    if let Some(job) = session.take_far_command_job() {
        let _ =
            session.apply_far_command_result(job.run(&tokio_util::sync::CancellationToken::new()));
    }
    run_large_work(&mut session, 0);
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
    check(&mut session, &directory);
    assert_eq!(external(&session), Some(ExternalChange::Changed));
    assert!(session.large.is_read_only(session.active()));
    assert_eq!(session.buffer().line_count(), LINES);
    let last = session
        .buffer()
        .line_index(LINES - 1)
        .expect("the line exists");
    assert!(session.buffer().line_text(last).is_err());
}

#[test]
fn a_file_that_disappears_keeps_the_resident_text() {
    let (directory, path, mut session) = opened();
    fs::remove_file(&path).expect("the file exists");

    check(&mut session, &directory);
    assert_eq!(external(&session), Some(ExternalChange::Missing));
    assert_eq!(first_line(&session), "000000000");
    assert_eq!(session.buffer().line_count(), LINES);
}

#[test]
fn the_forced_edit_command_reads_a_large_file_again() {
    let (_directory, path, mut session) = opened();
    type_keys(&mut session, "dd");
    change_in_place(&path);

    run_command(&mut session, "e!");
    run_file_request(&mut session);
    run_large_work(&mut session, usize::MAX);
    assert!(session.buffer().is_large());
    assert_eq!(first_line(&session), "changed!!");
    assert!(!session.buffer().is_modified());
    assert!(!session.large.is_read_only(session.active()));
}

#[test]
fn follow_mode_jumps_to_the_new_lines_of_a_growing_file() {
    let (_directory, path, mut session) = opened();
    press(&mut session, ' ');
    type_keys(&mut session, "gf");
    append(&path, "new one\nnew two\n");

    // The burst names the file, as the watcher does.
    burst(&mut session, &["large.txt"]);
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
    run_large_work(&mut session, usize::MAX);
    if let Some(job) = session.take_far_command_job() {
        let _ =
            session.apply_far_command_result(job.run(&tokio_util::sync::CancellationToken::new()));
    }
    run_large_work(&mut session, 0);
    assert_eq!(session.cursor().line().get(), LINES);
    let line = session.buffer().line_index(LINES).expect("the line exists");
    assert_eq!(session.buffer().line_text(line).as_deref(), Ok("new one"));
}

#[test]
fn a_growth_shows_behind_a_view_of_the_old_end() {
    let (directory, path, mut session) = opened();
    press(&mut session, 'G');
    if let Some(job) = session.take_far_command_job() {
        let _ =
            session.apply_far_command_result(job.run(&tokio_util::sync::CancellationToken::new()));
    }
    run_large_work(&mut session, 0);
    append(&path, "new one\n");

    // The old last page is longer now, and the view reads it again.
    check(&mut session, &directory);
    let line = |index: usize| {
        let buffer = session.buffer();
        buffer.line_text(buffer.line_index(index).expect("the line exists"))
    };
    assert_eq!(line(LINES - 1).as_deref(), Ok("000019659"));
    assert_eq!(line(LINES).as_deref(), Ok("new one"));
}

#[test]
fn a_replaced_file_shows_again_behind_a_view_of_its_end() {
    let (directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    run_large_work(&mut session, usize::MAX);
    let path = directory.path.join("large.txt");
    press(&mut session, 'G');
    if let Some(job) = session.take_far_command_job() {
        let _ =
            session.apply_far_command_result(job.run(&tokio_util::sync::CancellationToken::new()));
    }
    run_large_work(&mut session, 0);
    let replacement = directory.path.join("next.txt");
    fs::write(&replacement, numbered(LONG_LINES - 50)).expect("the directory takes the file");
    fs::rename(&replacement, &path).expect("the rename replaces the file");

    check(&mut session, &directory);
    assert_eq!(load(&session), Some(LoadState::Complete));
    assert_eq!(session.buffer().line_count(), LONG_LINES - 50);
    // The cursor was behind the loaded part of the new file, so it clamped.
    let cursor = session.cursor().line().get();
    let buffer = session.buffer();
    let line = buffer
        .line_index(cursor)
        .expect("the cursor is in the text");
    assert!(
        buffer.line_text(line).is_ok(),
        "the view of the cursor is resident"
    );
}
