//! Tests for the incoming changes of the session.

use ratatui::layout::Rect;
use ratatui::style::Color;

use kvim_core::{LineSpan, MergeConflict};
use kvim_runtime::ProcessOutput;
use kvim_settings::EditorSettings;
use kvim_terminal::KeyCode;
use kvim_workspace::GitHead;
use kvim_workspace::temp::TempDir;
use tokio_util::sync::CancellationToken;

use crate::changes::ChangeKind;
use crate::language::FloatContent;
use crate::session::test_root;
use crate::theme::{Theme, ThemeRole};

use super::*;
use crate::session::test_support::*;

/// Returns the incoming runs of the active buffer as `(first, end, kind)`.
fn runs(session: &Session) -> Vec<(usize, usize, ChangeKind)> {
    session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .iter()
        .map(|range| (range.first(), range.end(), range.kind()))
        .collect()
}

/// Returns the background of the first cell of each place of `needle` in the frame.
fn backgrounds(session: &Session, needle: &str) -> Vec<Option<Color>> {
    let buffer = draw(session);
    let area = *buffer.area();
    let mut found = Vec::new();
    for y in area.top()..area.bottom() {
        let row: String = (area.left()..area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        for (column, _) in row.match_indices(needle) {
            let x = area.left() + u16::try_from(column).expect("a row fits a cell column");
            found.push(buffer[(x, y)].style().bg);
        }
    }
    found
}

fn role_background(role: ThemeRole) -> Option<Color> {
    Theme::new().style(role).bg
}

#[test]
fn an_outside_change_highlights_its_lines_in_every_window_of_the_buffer() {
    let (directory, path, mut session) = opened_file(
        "session-incoming-windows",
        "main.rs",
        "alpha\nbravo\ncharlie\n",
    );
    split(&mut session);

    std::fs::write(&path, "alpha\nBRAVO\ncharlie\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(runs(&session), [(1, 2, ChangeKind::Incoming)]);
    let incoming = role_background(ThemeRole::Incoming);
    assert_eq!(backgrounds(&session, "BRAVO"), [incoming, incoming]);
    let plain = backgrounds(&session, "alpha");
    assert_eq!(plain.len(), 2);
    assert!(plain.iter().all(|background| *background != incoming));
}

#[test]
fn a_conflict_paints_with_its_role_in_a_focused_and_an_unfocused_window() {
    let (_directory, _path, mut session) =
        opened_file("session-incoming-conflict", "main.rs", "alpha\nbravo\n");
    split(&mut session);
    let buffer = session.active();
    let file = session.buffer().snapshot();
    let conflict = MergeConflict {
        base: LineSpan::new(1, 2),
        buffer: LineSpan::new(1, 2),
        file: LineSpan::new(1, 2),
    };
    session.record_conflicts(buffer, &[conflict], file, None);

    let conflict = role_background(ThemeRole::Conflict);
    assert_ne!(conflict, role_background(ThemeRole::Incoming));
    assert_eq!(backgrounds(&session, "bravo"), [conflict, conflict]);
}

#[test]
fn a_cursor_move_of_the_user_onto_a_range_ends_it() {
    let (directory, path, mut session) =
        opened_file("session-incoming-seen", "main.rs", "a\nb\nc\nd\n");
    std::fs::write(&path, "A\nb\nC\nd\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    let both = [(0, 1, ChangeKind::Incoming), (2, 3, ChangeKind::Incoming)];
    assert_eq!(runs(&session), both, "a change under the cursor stays");

    // A key that leaves the cursor in place ends nothing.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(runs(&session), both);
    press(&mut session, 'j');
    assert_eq!(runs(&session), both, "the cursor left the first range");
    press(&mut session, 'j');
    assert_eq!(runs(&session), [(0, 1, ChangeKind::Incoming)]);
}

#[test]
fn an_edit_moves_the_ranges_and_a_deleted_range_ends() {
    let (directory, path, mut session) =
        opened_file("session-incoming-edit", "main.rs", "a\nb\nc\nd\n");
    std::fs::write(&path, "a\nb\nC\nd\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(runs(&session), [(2, 3, ChangeKind::Incoming)]);

    type_keys(&mut session, "Onew");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(runs(&session), [(3, 4, ChangeKind::Incoming)]);

    // The deletion covers the range, so the cursor never stands on it.
    type_keys(&mut session, "jjdj");
    assert_eq!(session.buffer().to_string(), "new\na\nd\n");
    assert!(runs(&session).is_empty());
}

#[test]
fn the_incoming_highlights_setting_turns_the_layer_off() {
    let directory = TempDir::new("session-incoming-off");
    let path = directory.write("main.rs", "a\nb\n");
    let mut settings = EditorSettings::default();
    settings.changes.incoming_highlights = false;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    session.open_path(path.clone());
    run_file_request(&mut session);

    std::fs::write(&path, "a\nB\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.buffer().to_string(), "a\nB\n");
    assert!(runs(&session).is_empty());
}

/// Returns the rows of the open float, or `None` without one.
fn float_rows(session: &Session) -> Option<(&'static str, Vec<String>)> {
    let float = session.language_wait.float()?;
    let FloatContent::Text(rows) = &float.content else {
        panic!("a change float holds plain text");
    };
    Some((
        float.title,
        rows.iter().map(|row| row.text.clone()).collect(),
    ))
}

/// Returns the line and the column of the cursor.
fn place(session: &Session) -> (usize, usize) {
    let cursor = session.cursor();
    (cursor.line().get(), cursor.column().get())
}

/// Opens one file whose outside change replaced `before` with `after`.
fn changed_file(label: &str, before: &str, after: &str) -> (TempDir, Session) {
    let (directory, path, mut session) = opened_file(label, "main.rs", before);
    std::fs::write(&path, after).expect("the file is writable");
    burst(&mut session, &["main.rs"]);
    (directory, session)
}

/// Opens one file with the text `current` whose commit holds `committed`,
/// and runs the read and the difference of its commit marks.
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
    let job = session
        .take_commit_difference_job()
        .expect("the revision needs its difference");
    let _ = session.apply_commit_difference(job.run(&CancellationToken::new()));
    (directory, session)
}

fn leader_keys(session: &mut Session, keys: &str) {
    press(session, ' ');
    type_keys(session, keys);
}

#[test]
fn the_change_keys_report_a_buffer_without_a_change() {
    let (_directory, _path, mut session) = opened_file("session-change-none", "main.rs", "a\nb\n");
    for keys in ["]c", "[c"] {
        type_keys(&mut session, keys);
        assert_eq!(message(&session), NO_CHANGE_NOTE);
        assert_eq!(place(&session), (0, 0));
    }
    leader_keys(&mut session, "gp");
    assert_eq!(message(&session), NO_CHANGE_AT_CURSOR_NOTE);
    assert!(float_rows(&session).is_none());
    leader_keys(&mut session, "gx");
    assert_eq!(message(&session), NO_INCOMING_NOTE);
}

#[test]
fn one_incoming_change_is_visited_shown_and_seen() {
    let (_directory, mut session) = changed_file("session-change-one", "a\nb\nc\n", "a\n  B\nc\n");
    assert_eq!(runs(&session), [(1, 2, ChangeKind::Incoming)]);

    type_keys(&mut session, "]c");
    assert_eq!(place(&session), (1, 2), "the first non-blank character");
    assert!(
        runs(&session).is_empty(),
        "the visit marks the change as seen"
    );

    leader_keys(&mut session, "gp");
    assert_eq!(
        float_rows(&session),
        Some((" Previous text ", vec!["b".to_owned()]))
    );

    // The seen change leaves no incoming change and no commit change.
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "]c");
    assert_eq!(message(&session), NO_CHANGE_NOTE);
}

#[test]
fn several_incoming_changes_are_visited_in_order_and_no_step_wraps() {
    let (_directory, mut session) = changed_file(
        "session-change-several",
        "a\nb\nc\nd\ne\nf\n",
        "a\nB\nc\nD\ne\nF\n",
    );
    type_keys(&mut session, "]c");
    assert_eq!(place(&session).0, 1);
    type_keys(&mut session, "]c");
    assert_eq!(place(&session).0, 3);
    assert_eq!(runs(&session), [(5, 6, ChangeKind::Incoming)]);
    type_keys(&mut session, "gg[c");
    assert_eq!(message(&session), FIRST_CHANGE_NOTE);
    type_keys(&mut session, "]c");
    assert_eq!(place(&session).0, 5);
    assert!(runs(&session).is_empty());

    // A count steps over several changes.
    let (_directory, mut session) = changed_file(
        "session-change-count",
        "a\nb\nc\nd\ne\nf\n",
        "a\nB\nc\nD\nE\nf\n",
    );
    type_keys(&mut session, "G[c");
    assert_eq!(
        place(&session).0,
        3,
        "the step lands on the start of the change"
    );
    assert_eq!(runs(&session), [(1, 2, ChangeKind::Incoming)]);
    type_keys(&mut session, "gg2]c");
    assert_eq!(place(&session).0, 1, "the count stops at the last change");
    type_keys(&mut session, "]c");
    assert_eq!(message(&session), NO_CHANGE_NOTE);
}

#[test]
fn the_commit_changes_answer_while_no_incoming_change_exists() {
    let (_directory, mut session) =
        committed_file("session-change-commit", "a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
    type_keys(&mut session, "]c");
    assert_eq!(place(&session).0, 1);
    leader_keys(&mut session, "gp");
    assert_eq!(
        float_rows(&session),
        Some((" Committed text ", vec!["b".to_owned()]))
    );
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "]c");
    assert_eq!(place(&session).0, 4);
    leader_keys(&mut session, "gp");
    assert_eq!(message(&session), ADDED_CHANGE_NOTE);
    type_keys(&mut session, "]c");
    assert_eq!(message(&session), LAST_CHANGE_NOTE);
    type_keys(&mut session, "[c");
    assert_eq!(place(&session).0, 1);
    type_keys(&mut session, "k");
    leader_keys(&mut session, "gp");
    assert_eq!(message(&session), NO_CHANGE_AT_CURSOR_NOTE);
}

#[test]
fn the_incoming_changes_come_before_the_commit_changes() {
    let (directory, mut session) =
        committed_file("session-change-layers", "a\nb\nc\n", "a\nB\nc\n");
    let path = directory.path.join("main.rs");
    std::fs::write(&path, "a\nB\nC\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(runs(&session), [(2, 3, ChangeKind::Incoming)]);
    type_keys(&mut session, "]c");
    assert_eq!(
        place(&session).0,
        2,
        "the incoming change skips the commit change"
    );
    type_keys(&mut session, "[c");
    assert_eq!(
        place(&session).0,
        1,
        "the commit change answers after the visit"
    );
}

#[test]
fn the_float_names_the_source_and_a_conflict_shows_the_file() {
    let (_directory, _path, mut session) =
        opened_file("session-change-source", "main.rs", "a\nb\nc\n");
    let buffer = session.active();
    let generation = session.buffer().revision().generation();
    let before = Arc::new(session.buffer().snapshot());
    let hunk = LineHunk {
        old: LineSpan::new(0, 1),
        new: LineSpan::new(0, 1),
    };
    session.incoming.record(
        buffer,
        generation,
        &[hunk],
        3,
        &PreviousText::new(Arc::clone(&before), Some(Arc::from("agent"))),
    );
    leader_keys(&mut session, "gp");
    assert_eq!(
        float_rows(&session),
        Some((
            " Previous text ",
            vec!["source: agent".to_owned(), "a".to_owned()]
        ))
    );
    press_code(&mut session, KeyCode::Esc);

    let conflict = MergeConflict {
        base: LineSpan::new(2, 3),
        buffer: LineSpan::new(2, 3),
        file: LineSpan::new(1, 2),
    };
    session.record_conflicts(buffer, &[conflict], session.buffer().snapshot(), None);
    type_keys(&mut session, "G");
    leader_keys(&mut session, "gp");
    assert_eq!(
        float_rows(&session),
        Some((" File text ", vec!["b".to_owned()]))
    );
}

#[test]
fn space_gx_marks_every_incoming_change_seen_and_keeps_a_conflict() {
    let (_directory, mut session) =
        changed_file("session-change-seen", "a\nb\nc\nd\n", "a\nB\nc\nD\n");
    let buffer = session.active();
    let conflict = MergeConflict {
        base: LineSpan::new(0, 1),
        buffer: LineSpan::new(0, 1),
        file: LineSpan::new(0, 1),
    };
    session.record_conflicts(buffer, &[conflict], session.buffer().snapshot(), None);
    type_keys(&mut session, "G");
    leader_keys(&mut session, "gx");
    assert_eq!(runs(&session), [(0, 1, ChangeKind::Conflict)]);
    leader_keys(&mut session, "gx");
    assert_eq!(message(&session), NO_INCOMING_NOTE);
    // The seen changes keep their previous text.
    leader_keys(&mut session, "gp");
    assert_eq!(
        float_rows(&session),
        Some((" Previous text ", vec!["d".to_owned()]))
    );
}
