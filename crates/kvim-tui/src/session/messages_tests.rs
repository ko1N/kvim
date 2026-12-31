//! Tests for the message line and the editor log of the session.

use tokio_util::sync::CancellationToken;

use kvim_language::LspError;
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;

use crate::log::LOG_ENTRIES_MAX;

use super::*;
use crate::session::test_support::*;

#[test]
fn the_log_command_opens_a_snapshot_that_holds_a_replaced_message() {
    let mut session = session(60, 12);
    let (replaced, newest) = report_two_messages(&mut session);

    // `:l` is the declared abbreviation of `:logs`.
    let rows = open_log(&mut session, "l");
    assert_eq!(rows.len(), 2, "the log holds both messages, not {rows:?}");
    assert!(
        rows[0].ends_with(&replaced),
        "the replaced message survives in {:?}",
        rows[0]
    );
    assert!(
        rows[1].ends_with(&newest),
        "the newest message is the last row, not {:?}",
        rows[1]
    );
    assert!(
        rows[0].contains("ERROR MESSAGE"),
        "one entry names its severity and its source in {:?}",
        rows[0]
    );

    // The buffer is an ordinary scratch buffer over generated text.
    assert_eq!(session.active_buffer().path(), None);
    assert!(
        !session.active_buffer().is_modified(),
        "the new buffer holds no unsaved change"
    );
    // The command line clears the message line when it opens, exactly as it
    // does for every other command, and the log command reports nothing.
    assert_eq!(message(&session), "");
}

#[test]
fn an_edit_of_the_log_buffer_changes_no_entry_and_a_second_log_builds_a_new_snapshot() {
    let mut session = session(60, 12);
    let (_, newest) = report_two_messages(&mut session);
    let rows = open_log(&mut session, "logs");
    let edited = session.buffers().ids();

    // The user edits the snapshot like any other buffer.
    press(&mut session, 'i');
    type_keys(&mut session, "note");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());

    // The edit changed no entry, so the next snapshot holds the same rows.
    assert_eq!(open_log(&mut session, "logs"), rows);

    // The same report reaches the log again. The log collapses a repeated
    // report, so the next snapshot counts it instead of adding one row.
    press(&mut session, ':');
    type_keys(&mut session, "wqall");
    press_code(&mut session, KeyCode::Enter);
    let grown = open_log(&mut session, "logs");
    assert_eq!(grown.len(), 2, "a repeated report adds no row to {grown:?}");
    assert!(
        grown[1].ends_with(&format!("{newest} (x2)")),
        "the repeat raises the count of the newest entry, not {:?}",
        grown[1]
    );
    assert_ne!(grown, rows, "the command builds the snapshot again");

    // Every earlier snapshot stayed as it was.
    let first = edited
        .last()
        .and_then(|id| session.buffers().get(*id))
        .expect("the first log buffer is still loaded");
    assert!(
        first.text().to_string().starts_with("note"),
        "the first log buffer keeps the edit of the user"
    );
}

#[test]
fn a_new_command_clears_the_previous_message() {
    let mut session = session(60, 10);
    press(&mut session, 'u');
    assert_eq!(message(&session), "no further change");
    press(&mut session, 'j');
    assert_eq!(message(&session), "");
}

#[test]
fn a_language_notice_leaves_a_warning_on_the_message_line() {
    let directory = TempDir::new("session-recovery-notice");
    let path = directory.write("a.txt", "disk\n");
    let _first = recovery_session(&directory, &path);
    let mut second = recovery_session(&directory, &path);

    refuse_language_requests_with(&mut second, || LspError::NoServerDeclared);

    assert_eq!(message(&second), "a.txt is open in another kvim process");
    assert!(
        second
            .out
            .messages
            .log
            .snapshot()
            .contains("no language server serves this buffer")
    );
}

#[test]
fn a_burst_of_obsolete_analyses_costs_one_log_entry_and_keeps_an_earlier_report() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");

    // One report reaches the message line before the burst starts.
    press(&mut session, ':');
    type_keys(&mut session, "nosuchcommand");
    press_code(&mut session, KeyCode::Enter);
    let earlier = message(&session);
    assert!(!earlier.is_empty(), "the command line rejected the command");

    // The user types while every analysis runs, so every result is obsolete.
    let burst = LOG_ENTRIES_MAX + 16;
    for _ in 0..burst {
        let request = session
            .take_analysis_request()
            .expect("the changed buffer needs one analysis");
        let obsolete = request.run(&CancellationToken::new());
        press(&mut session, 'o');
        press_code(&mut session, KeyCode::Esc);
        assert_eq!(
            session.apply_analysis_result(obsolete),
            Redraw::Skipped,
            "an obsolete buffer version changes nothing"
        );
    }

    let rows = open_log(&mut session, "logs");
    let jobs: Vec<&String> = rows.iter().filter(|row| row.contains(" JOB ")).collect();
    assert_eq!(
        jobs.len(),
        1,
        "the whole burst costs one entry, but the log holds {jobs:?}"
    );
    assert!(
        jobs[0].ends_with(&format!("analysis rejected: the buffer changed (x{burst})")),
        "the entry names its job, its outcome, and its count, not {:?}",
        jobs[0]
    );
    assert!(
        rows.iter().any(|row| row.ends_with(&earlier)),
        "the report from before the burst is still in {rows:?}"
    );
}
