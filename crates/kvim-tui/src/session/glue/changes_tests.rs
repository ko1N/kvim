//! Tests for the incoming changes of the session.

use ratatui::layout::Rect;
use ratatui::style::Color;

use kvim_core::{LineSpan, MergeConflict};
use kvim_settings::EditorSettings;
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;

use crate::changes::ChangeKind;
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
    session.record_conflicts(buffer, &[conflict], file);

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
