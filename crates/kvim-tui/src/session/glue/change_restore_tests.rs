//! Tests for `Space gu`, which brings back the previous text of one change.

use std::sync::Arc;

use kvim_core::{BufferBytesMax, LineHunk, MergeConflict, TextBuffer};
use kvim_runtime::ProcessOutput;
use kvim_workspace::GitHead;
use kvim_workspace::temp::TempDir;
use tokio_util::sync::CancellationToken;

use crate::changes::PreviousText;

use super::*;
use crate::session::test_support::*;

fn leader_keys(session: &mut Session, keys: &str) {
    press(session, ' ');
    type_keys(session, keys);
}

fn content(session: &Session) -> String {
    session.buffer().file_content().unwrap()
}

fn incoming_count(session: &Session) -> usize {
    session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .len()
}

/// Runs the difference of the commit marks for the current buffer revision.
fn compare(session: &mut Session) {
    let job = session
        .take_commit_difference_job()
        .expect("the revision needs its difference");
    let _ = session.apply_commit_difference(job.run(&CancellationToken::new()));
}

/// Opens one file with the text `current` whose commit holds `committed`.
fn committed_file(label: &str, committed: &str, current: &str) -> (TempDir, Session) {
    let (directory, _path, mut session) = opened_file(label, "main.rs", current);
    session.set_commit_head(Some(&GitHead::Commit("c0ffee".to_owned())));
    let job = session
        .take_commit_text_job()
        .expect("the buffer needs its committed text");
    let output = ProcessOutput {
        status_code: Some(0),
        stdout: format!("c0ffee blob {}\n{committed}\n", committed.len()).into_bytes(),
        stderr: Vec::new(),
        truncated: false,
    };
    let _ = session.apply_commit_text(job.publish(&output));
    compare(&mut session);
    (directory, session)
}

#[test]
fn an_incoming_change_takes_its_previous_lines_and_u_undoes_it() {
    let (directory, path, mut session) =
        opened_file("session-restore-incoming", "main.rs", "a\nb\nc\n");
    std::fs::write(&path, "a\n  B\nX\nc\n").expect("the file is writable");
    burst(&mut session, &["main.rs"]);
    assert_eq!(incoming_count(&session), 1);

    type_keys(&mut session, "jj");
    leader_keys(&mut session, "gu");
    assert_eq!(content(&session), "a\nb\nc\n");
    assert_eq!(session.cursor().line().get(), 1);
    assert_eq!(incoming_count(&session), 0, "the replaced range ends");
    assert!(session.buffer().is_modified());

    type_keys(&mut session, "u");
    assert_eq!(content(&session), "a\n  B\nX\nc\n", "one undo step");
    drop(directory);
}

#[test]
fn a_commit_change_takes_its_committed_lines() {
    let (_directory, mut session) =
        committed_file("session-restore-commit", "a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
    type_keys(&mut session, "j");
    leader_keys(&mut session, "gu");
    assert_eq!(content(&session), "a\nb\nc\nd\ne\n");

    // The marks name the older text until the next difference returns.
    type_keys(&mut session, "G");
    leader_keys(&mut session, "gu");
    assert_eq!(message(&session), STALE_MARKS_NOTE);
    assert_eq!(content(&session), "a\nb\nc\nd\ne\n");
    compare(&mut session);
    leader_keys(&mut session, "gu");
    assert_eq!(content(&session), "a\nb\nc\nd\n", "an added change goes");

    type_keys(&mut session, "u");
    assert_eq!(content(&session), "a\nb\nc\nd\ne\n");
    type_keys(&mut session, "u");
    assert_eq!(content(&session), "a\nB\nc\nd\ne\n");
}

#[test]
fn a_deleted_commit_change_brings_its_lines_back() {
    let (_directory, mut session) =
        committed_file("session-restore-deleted", "a\nb\nc\n", "a\nc\n");
    type_keys(&mut session, "j");
    leader_keys(&mut session, "gu");
    assert_eq!(content(&session), "a\nb\nc\n");
    type_keys(&mut session, "u");
    assert_eq!(content(&session), "a\nc\n");
}

#[test]
fn a_conflict_takes_the_lines_of_the_file() {
    let (_directory, _path, mut session) =
        opened_file("session-restore-conflict", "main.rs", "a\nmine\nc\n");
    let buffer = session.active();
    let file = TextBuffer::from_text("a\ntheirs\nc\n", BufferBytesMax::default())
        .expect("the text is small");
    let conflict = MergeConflict {
        base: LineSpan::new(1, 2),
        buffer: LineSpan::new(1, 2),
        file: LineSpan::new(1, 2),
    };
    session.record_conflicts(buffer, &[conflict], file, None);

    type_keys(&mut session, "j");
    leader_keys(&mut session, "gu");
    assert_eq!(content(&session), "a\ntheirs\nc\n");
    assert_eq!(incoming_count(&session), 0, "the conflict ends");
    type_keys(&mut session, "u");
    assert_eq!(content(&session), "a\nmine\nc\n");
}

#[test]
fn a_change_without_its_base_changes_nothing() {
    let (_directory, _path, mut session) =
        opened_file("session-restore-gone", "main.rs", "a\nb\nc\n");
    leader_keys(&mut session, "gu");
    assert_eq!(message(&session), NO_CHANGE_AT_CURSOR_NOTE);

    // The previous text holds no line 5, so the change lost its base.
    let buffer = session.active();
    let generation = session.buffer().revision().generation();
    let before = Arc::new(session.buffer().snapshot());
    let hunk = LineHunk {
        old: LineSpan::new(5, 6),
        new: LineSpan::new(0, 1),
    };
    session.incoming.record(
        buffer,
        generation,
        &[hunk],
        3,
        &PreviousText::new(before, None),
    );
    leader_keys(&mut session, "gu");
    assert_eq!(message(&session), BASE_GONE_NOTE);
    assert_eq!(content(&session), "a\nb\nc\n");
    assert!(!session.buffer().is_modified());
}
