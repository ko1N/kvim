//! Session tests for a file above the threshold: the open, the load, the
//! pages of a view, and the command that waits for the load.

use tokio_util::sync::CancellationToken;

use kvim_core::PAGE_BYTES;
use kvim_input::{Command, Mode};
use kvim_terminal::KeyCode;
use kvim_workspace::INDEX_BATCH_PAGES;
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::glue::residency::REGISTER_SKIPPED_NOTE;
use crate::session::large_file::{LARGE_READ_ONLY_NOTE, LoadState};
use crate::session::test_support::*;

/// Returns `lines` numbered lines of ten bytes each.
pub(in crate::session) fn numbered(lines: usize) -> String {
    let mut text = String::with_capacity(lines * 10);
    for line in 0..lines {
        text.push_str(&format!("{line:09}\n"));
    }
    text
}

/// The lines of a file that needs a second part of the index pass.
pub(in crate::session) const LONG_LINES: usize = (INDEX_BATCH_PAGES + 2) * PAGE_BYTES / 10;

/// Opens `content` as a large file: the threshold of the session is below it.
pub(in crate::session) fn open_large(content: &[u8]) -> (TempDir, Session) {
    let directory = TempDir::new("session-large");
    let path = directory.path.join("large.txt");
    std::fs::write(&path, content).expect("the temporary directory takes the file");
    let mut session = file_session(&directory.path);
    session.env.settings.files.large_file_bytes = 1024;
    session.open_path(path);
    run_file_request(&mut session);
    assert!(
        session.buffer().is_large(),
        "the file is above the threshold"
    );
    (directory, session)
}

/// Runs the jobs of the large buffers that wait, as the driver does, until
/// `parts` parts of an index pass ran or no job waits.
pub(in crate::session) fn run_large_work(session: &mut Session, parts: usize) {
    let mut index_parts = 0;
    loop {
        let index = (index_parts < parts)
            .then(|| session.take_large_index_job())
            .flatten();
        index_parts += usize::from(index.is_some());
        let jobs: Vec<LargeJob> = index
            .into_iter()
            .chain(session.take_large_pin_job())
            .collect();
        if jobs.is_empty() {
            return;
        }
        for job in jobs {
            let _ = session.apply_large_result(job.run(&CancellationToken::new()));
        }
    }
}

/// Runs the far command that waits, and the page reads behind it.
fn run_far(session: &mut Session) {
    let job = session
        .take_far_command_job()
        .expect("a far command waits for its worker");
    let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
    run_large_work(session, 0);
}

fn cursor_line(session: &Session) -> usize {
    session.cursor().line().get()
}

fn load(session: &Session) -> Option<LoadState> {
    session.large.load(session.active())
}

#[test]
fn a_large_file_shows_at_once_with_a_notice_and_its_load_state() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());

    assert!(message(&session).contains("no language server"));
    let frame = frame_text(&session);
    assert!(frame.contains("000000000"), "{frame}");
    assert!(frame.contains("loading 99 %"), "{frame}");
    assert!(matches!(load(&session), Some(LoadState::Running { .. })));
    // The buffer holds the lines that the index reached.
    let loaded = session.buffer().line_count();
    assert!(loaded < LONG_LINES);

    // No service that needs the complete text starts.
    assert!(session.take_analysis_request().is_none());
    assert!(session.document_path(session.active()).is_none());

    run_large_work(&mut session, usize::MAX);
    assert_eq!(load(&session), Some(LoadState::Complete));
    assert_eq!(session.buffer().line_count(), LONG_LINES);
    assert!(!frame_text(&session).contains("loading"));
}

#[test]
fn a_motion_and_a_search_in_the_loaded_part_stay_on_the_loop() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());

    type_keys(&mut session, "5j");
    assert_eq!(cursor_line(&session), 5);
    type_keys(&mut session, "/000000040");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(cursor_line(&session), 40);
    assert!(session.take_far_command_job().is_none());
    assert!(session.input_wait().is_none());
    assert!(matches!(load(&session), Some(LoadState::Running { .. })));
}

#[test]
fn a_jump_to_the_last_line_waits_for_the_load() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());

    press(&mut session, 'G');
    assert_eq!(cursor_line(&session), 0, "the command waits");
    assert!(session.input_wait().is_some());
    let notice = session.waiting_notice().expect("the wait has a notice");
    assert!(notice.contains("waits for the load"), "{notice}");
    // Later input waits behind the command (D-017).
    press(&mut session, 'k');

    run_large_work(&mut session, usize::MAX);
    // The load ended, and the command ran again: on a worker, with its pages.
    run_far(&mut session);
    assert_eq!(cursor_line(&session), LONG_LINES - 1);
    run_held(&mut session);
    assert_eq!(cursor_line(&session), LONG_LINES - 2);
    let frame = frame_text(&session);
    assert!(frame.contains(&format!("{:09}", LONG_LINES - 1)), "{frame}");
}

#[test]
fn a_search_past_the_loaded_part_waits_for_the_next_part() {
    // Long lines keep the scan of the loaded part short.
    let filler = "x".repeat(4000);
    let lines = (INDEX_BATCH_PAGES + 2) * PAGE_BYTES / (filler.len() + 10);
    let mut text = String::new();
    for line in 0..lines {
        text.push_str(&format!("{line:08} {filler}\n"));
    }
    let (_directory, mut session) = open_large(text.as_bytes());
    let target = lines - 5;

    type_keys(&mut session, &format!("/{target:08} x"));
    press_code(&mut session, KeyCode::Enter);
    // The match is far, so a worker searches. It reaches the loaded end.
    run_far(&mut session);
    assert_eq!(cursor_line(&session), 0);
    assert!(session.input_wait().is_some());

    run_large_work(&mut session, usize::MAX);
    run_far(&mut session);
    assert_eq!(cursor_line(&session), target);
    assert!(session.input_wait().is_none());
}

#[test]
fn ctrl_c_stops_the_waiting_command_and_then_the_load() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    press(&mut session, 'G');
    type_keys(&mut session, "dd");

    press_ctrl(&mut session, 'c');
    assert!(session.input_wait().is_none());
    assert!(matches!(load(&session), Some(LoadState::Running { .. })));
    run_held(&mut session);
    assert!(!session.buffer().is_modified(), "the held key was dropped");

    press_ctrl(&mut session, 'c');
    assert_eq!(load(&session), Some(LoadState::Stopped));
    assert_eq!(message(&session), LOAD_STOPPED_NOTE);
    assert!(session.take_large_index_job().is_none());
    // The loaded part stays as a read-only buffer.
    let lines = session.buffer().line_count();
    type_keys(&mut session, "dd");
    assert_eq!(message(&session), LARGE_READ_ONLY_NOTE);
    assert!(!session.buffer().is_modified());
    press(&mut session, 'G');
    run_far(&mut session);
    assert_eq!(cursor_line(&session), lines - 1);
}

#[test]
fn a_far_jump_brings_the_pages_of_its_view() {
    let lines = 4 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());
    assert_eq!(load(&session), Some(LoadState::Complete));

    press(&mut session, 'G');
    assert_eq!(
        cursor_line(&session),
        0,
        "the loop holds no page of the end"
    );
    run_far(&mut session);
    assert_eq!(cursor_line(&session), lines - 1);
    // The view changed with its pages: the frame shows the text at once.
    assert!(session.take_large_pin_job().is_none());
    let frame = frame_text(&session);
    assert!(frame.contains(&format!("{:09}", lines - 1)), "{frame}");

    // The way back reads the pages that the cache still holds.
    type_keys(&mut session, "gg");
    assert!(session.take_far_command_job().is_none());
    assert_eq!(cursor_line(&session), 0);
}

#[test]
fn a_line_number_of_the_command_line_jumps_as_the_count_does() {
    let lines = 4 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());

    run_command(&mut session, &format!("{}", lines - 100));
    run_far(&mut session);
    assert_eq!(cursor_line(&session), lines - 101);

    // A line behind the loaded part waits for the load.
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    run_command(&mut session, &format!("{}", LONG_LINES - 100));
    assert!(session.input_wait().is_some());
    run_large_work(&mut session, usize::MAX);
    run_far(&mut session);
    assert_eq!(cursor_line(&session), LONG_LINES - 101);
}

#[test]
fn a_view_without_its_pages_asks_the_page_service() {
    let lines = 4 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());

    session.large.clear_pages(session.active());
    let frame = frame_text(&session);
    assert!(
        !frame.contains("000000000"),
        "no frame reads the file: {frame}"
    );

    run_large_work(&mut session, 0);
    assert!(frame_text(&session).contains("000000000"));
    // The same lines ask once.
    assert!(session.take_large_pin_job().is_none());
}

#[test]
fn a_file_that_is_not_text_opens_read_only_up_to_the_invalid_byte() {
    let mut content = numbered(PAGE_BYTES / 10).into_bytes();
    let valid = content.len();
    content.extend_from_slice(b"\xff\xfe rest\n");
    let (_directory, mut session) = open_large(&content);

    assert_eq!(load(&session), Some(LoadState::Stopped));
    assert!(
        message(&session).contains(&format!("not UTF-8 text at byte {valid}")),
        "{}",
        message(&session)
    );
    type_keys(&mut session, "dd");
    assert_eq!(message(&session), LARGE_READ_ONLY_NOTE);
    assert_eq!(session.mode(), Mode::Normal);
}

#[test]
fn a_closed_buffer_ends_its_load() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    let job = session.take_large_index_job().expect("the load goes on");

    let _ = session.apply_command(Command::UnloadBuffer, None, None, NOW);
    assert!(
        !session.buffer().is_large(),
        "the scratch buffer took the window"
    );
    // The part that ran applies nothing, and no further part starts.
    assert_eq!(
        session.apply_large_result(job.run(&CancellationToken::new())),
        Redraw::Skipped
    );
    assert!(session.take_large_index_job().is_none());
}

fn first_line(session: &Session) -> String {
    let buffer = session.buffer();
    buffer
        .line_text(buffer.line_index(0).expect("every buffer holds line zero"))
        .expect("the first page is resident")
}

#[test]
fn an_edit_in_front_of_the_loaded_end_works_while_the_buffer_grows() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());
    let loaded = session.buffer().line_count();

    type_keys(&mut session, "dd");
    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().line_count(), loaded - 1);
    assert_eq!(first_line(&session), "000000001");
    type_keys(&mut session, "ix");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(first_line(&session), "x000000001");

    // The load goes on behind the edits, and no edit is lost.
    run_large_work(&mut session, usize::MAX);
    assert_eq!(load(&session), Some(LoadState::Complete));
    assert_eq!(session.buffer().line_count(), LONG_LINES - 1);
    assert_eq!(first_line(&session), "x000000001");

    // Each step undoes alone, also behind the load.
    press(&mut session, 'u');
    assert_eq!(first_line(&session), "000000001");
    press(&mut session, 'u');
    assert_eq!(first_line(&session), "000000000");
    assert_eq!(session.buffer().line_count(), LONG_LINES);
    assert!(!session.buffer().is_modified());
    press_ctrl(&mut session, 'r');
    assert_eq!(first_line(&session), "000000001");
}

#[test]
fn an_edit_at_the_loaded_end_waits_for_the_load() {
    let (_directory, mut session) = open_large(numbered(LONG_LINES).as_bytes());

    // `G` waits for the load, and the delete waits behind it (D-017).
    type_keys(&mut session, "Gdd");
    assert!(!session.buffer().is_modified());
    run_large_work(&mut session, usize::MAX);
    run_far(&mut session);
    run_held(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().line_count(), LONG_LINES - 1);
    assert_eq!(cursor_line(&session), LONG_LINES - 2);
    assert!(session.buffer().is_modified());
}

#[test]
fn a_far_edit_undoes_and_repeats() {
    let lines = 4 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());
    press(&mut session, 'G');
    run_far(&mut session);

    type_keys(&mut session, "dd");
    assert_eq!(session.buffer().line_count(), lines - 1);
    press(&mut session, '.');
    assert_eq!(session.buffer().line_count(), lines - 2);

    // The undo of a far change needs the pages of its place.
    type_keys(&mut session, "gg");
    press(&mut session, 'u');
    if session.take_far_command_job().is_some() {
        panic!("the loop holds the pages of both places");
    }
    assert_eq!(session.buffer().line_count(), lines - 1);

    session.large.clear_pages(session.active());
    press(&mut session, 'u');
    run_far(&mut session);
    assert_eq!(session.buffer().line_count(), lines);
    assert_eq!(cursor_line(&session), lines - 1);
    assert!(!session.buffer().is_modified());
}

#[test]
fn a_delete_above_the_register_limit_works_and_fills_no_register() {
    // The file is larger than the largest register value.
    let lines = 340 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());
    run_large_work(&mut session, usize::MAX);
    type_keys(&mut session, "yy");
    let yanked = session.registers.unnamed().cloned();
    assert!(yanked.is_some());

    type_keys(&mut session, "dG");
    run_far(&mut session);

    assert_eq!(message(&session), REGISTER_SKIPPED_NOTE);
    assert_eq!(session.buffer().logical_len_bytes(), 0);
    assert_eq!(session.registers.unnamed().cloned(), yanked);

    press(&mut session, 'u');
    if session.far.is_active() {
        run_far(&mut session);
    }
    assert_eq!(session.buffer().line_count(), lines);
    assert_eq!(first_line(&session), "000000000");
}

#[test]
fn a_line_of_many_pages_scrolls_sideways_and_edits_on_the_loop() {
    let line = format!("{}END", "ab".repeat(32 * PAGE_BYTES));
    let (_directory, mut session) = open_large(format!("head\n{line}\ntail\n").as_bytes());
    run_large_work(&mut session, usize::MAX);
    assert_eq!(load(&session), Some(LoadState::Complete));

    type_keys(&mut session, "j$");
    assert_eq!(session.cursor().column().get(), line.len() - 1);
    assert!(session.take_far_command_job().is_none());
    assert!(session.input_wait().is_none());
    // The view reads the pages of its visible part, and no other page.
    run_large_work(&mut session, 0);
    assert!(
        frame_text(&session).contains("abEND"),
        "{}",
        frame_text(&session)
    );

    type_keys(&mut session, "dl");
    assert!(session.take_far_command_job().is_none());
    let frame = frame_text(&session);
    assert!(frame.contains("abEN") && !frame.contains("END"), "{frame}");
    let buffer = session.buffer();
    let long = buffer.line_index(1).expect("the long line exists");
    assert_eq!(buffer.line_len_chars(long), Ok(line.len() - 1));

    press(&mut session, '0');
    run_large_work(&mut session, 0);
    assert!(frame_text(&session).contains("ababab"));
    assert!(session.take_far_command_job().is_none());
}

#[test]
fn a_large_buffer_that_shrinks_to_the_threshold_opens_its_document_from_its_file() {
    let lines = 3 * PAGE_BYTES / 10;
    let (_directory, mut session) = open_large(numbered(lines).as_bytes());
    run_large_work(&mut session, usize::MAX);
    let mut requests = Vec::new();
    while let Some(request) = session.take_language_request() {
        requests.push(request);
    }
    assert!(
        requests.is_empty(),
        "a large file has no document: {requests:?}"
    );

    session.env.settings.files.large_file_bytes = 30;
    type_keys(&mut session, "4GdG");
    if session.far.is_active() {
        run_far(&mut session);
    }
    assert_eq!(session.buffer().logical_len_bytes(), 30);
    assert_eq!(message(&session), crate::session::whole_text::BELOW_NOTE);
    // The loop holds no page now, so only a read of the file builds the text.
    session.large.clear_pages(session.active());
    let start = session.take_language_request();
    assert!(
        matches!(start, Some(crate::language::LanguageRequest::Start { .. })),
        "the servers of the path start first, not {start:?}"
    );
    let request = session
        .take_language_request()
        .expect("the shrink opens the document");
    let crate::language::LanguageRequest::Open { text, .. } = request else {
        panic!("the open follows, not {request:?}");
    };
    assert_eq!(
        text.build().as_deref(),
        Some("000000000\n000000001\n000000002\n")
    );
}
