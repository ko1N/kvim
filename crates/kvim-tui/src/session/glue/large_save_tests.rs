//! Session tests for the save of a large buffer.

use std::fs;

use tokio_util::sync::CancellationToken;

use kvim_core::PAGE_BYTES;
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::glue::large_file::tests::{LONG_LINES, numbered, open_large, run_large_work};
use crate::session::large_file::LARGE_SAVE_NOTE;
use crate::session::test_support::*;

fn first_line(session: &Session) -> String {
    let buffer = session.buffer();
    buffer
        .line_text(buffer.line_index(0).expect("every buffer holds line zero"))
        .expect("the first page is resident")
}

fn on_disk(directory: &TempDir) -> String {
    fs::read_to_string(directory.path.join("large.txt")).expect("the file exists")
}

fn save(session: &mut Session) {
    run_command(session, "w");
    run_file_request(session);
    run_large_work(session, 0);
}

fn run_far(session: &mut Session) {
    let job = session
        .take_far_command_job()
        .expect("a far command waits for its worker");
    let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
    run_large_work(session, 0);
}

#[test]
fn a_large_buffer_saves_and_undo_reads_the_old_file() {
    let lines = 4 * PAGE_BYTES / 10;
    let content = numbered(lines);
    let (directory, mut session) = open_large(content.as_bytes());
    run_large_work(&mut session, usize::MAX);

    type_keys(&mut session, "dd");
    save(&mut session);
    assert!(
        message(&session).contains("written"),
        "{}",
        message(&session)
    );
    assert!(
        on_disk(&directory) == content[10..],
        "the file holds the text"
    );
    assert!(!session.buffer().is_modified());
    // The view shows the new file at once.
    assert_eq!(first_line(&session), "000000001");
    let paged = session.buffer().paged_text().expect("the buffer is large");
    assert_eq!(paged.pieces().len(), 1);
    assert_eq!(paged.file_number(), 1);

    // The step in front of the save reads the old file, which stays open.
    press(&mut session, 'u');
    assert_eq!(first_line(&session), "000000000");
    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().line_count(), lines);
    press_ctrl(&mut session, 'r');
    assert_eq!(first_line(&session), "000000001");
    assert!(!session.buffer().is_modified());

    // A far edit of the new file saves again.
    press(&mut session, 'G');
    run_far(&mut session);
    type_keys(&mut session, "dd");
    save(&mut session);
    let expected = &content[10..content.len() - 10];
    assert!(on_disk(&directory) == expected, "the file holds the text");
    assert_eq!(session.buffer().line_count(), lines - 2);
}

#[test]
fn a_save_of_the_old_state_writes_the_old_text_again() {
    let content = numbered(2 * PAGE_BYTES / 10);
    let (directory, mut session) = open_large(content.as_bytes());
    run_large_work(&mut session, usize::MAX);
    type_keys(&mut session, "dd");
    save(&mut session);

    press(&mut session, 'u');
    save(&mut session);
    assert!(
        on_disk(&directory) == content,
        "the file holds the old text"
    );
    assert!(!session.buffer().is_modified());
    let paged = session.buffer().paged_text().expect("the buffer is large");
    assert_eq!(paged.file_number(), 2);
    // The redo step still reads the file of the first save.
    press_ctrl(&mut session, 'r');
    assert_eq!(first_line(&session), "000000001");
}

#[test]
fn an_edit_behind_an_undone_save_closes_the_newer_file() {
    let content = numbered(2 * PAGE_BYTES / 10);
    let (_directory, mut session) = open_large(content.as_bytes());
    run_large_work(&mut session, usize::MAX);
    type_keys(&mut session, "dd");
    save(&mut session);
    let buffer = session.active();
    assert!(session.large.holds_old_files(buffer));

    press(&mut session, 'u');
    type_keys(&mut session, "jdd");
    // The redo step was the last state of the saved file.
    session.large.clear_pages(buffer);
    run_large_work(&mut session, 0);
    assert!(!session.large.holds_old_files(buffer));
    assert_eq!(first_line(&session), "000000000");
    assert_eq!(session.buffer().line_count(), content.len() / 10 - 1);
}

#[test]
fn a_buffer_that_still_loads_refuses_its_save() {
    let content = numbered(LONG_LINES);
    let (directory, mut session) = open_large(content.as_bytes());

    run_command(&mut session, "w");
    assert_eq!(message(&session), LARGE_SAVE_NOTE);
    assert!(session.take_file_request().is_none());
    assert_eq!(
        fs::metadata(directory.path.join("large.txt"))
            .expect("the file exists")
            .len(),
        content.len() as u64
    );
}

#[test]
fn the_undo_file_of_a_large_buffer_returns_behind_a_long_load() {
    let content = numbered(LONG_LINES);
    let (directory, mut session) = open_large(content.as_bytes());
    let state = directory.path.join("state");
    session.recovery.state_directory = Some(state.clone());
    run_large_work(&mut session, usize::MAX);
    type_keys(&mut session, "dd");
    save(&mut session);
    assert!(
        message(&session).contains("written"),
        "{}",
        message(&session)
    );

    // The next session loads the file in parts, and the last part reads the
    // undo file.
    let mut next = file_session(&directory.path);
    next.env.settings.files.large_file_bytes = 1024;
    next.recovery.state_directory = Some(state);
    next.open_path(directory.path.join("large.txt"));
    run_file_request(&mut next);
    run_large_work(&mut next, usize::MAX);
    assert_eq!(next.buffer().line_count(), LONG_LINES - 1);
    assert!(!next.buffer().is_modified());
    press(&mut next, 'u');
    assert_eq!(next.buffer().line_count(), LONG_LINES);
    assert_eq!(first_line(&next), "000000000");
    assert!(next.buffer().is_modified());
}
