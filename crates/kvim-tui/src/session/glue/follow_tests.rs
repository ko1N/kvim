//! Tests for the follow window of the session.

use std::fmt::Write as _;
use std::path::Path;

use kvim_input::Command;
use kvim_terminal::KeyCode;

use super::*;
use crate::session::test_support::*;

/// Returns 30 numbered lines with `changed` in place of each line of `at`.
fn lines(at: &[usize]) -> String {
    let mut text = String::new();
    for line in 0..30 {
        if at.contains(&line) {
            text.push_str("changed\n");
        } else {
            let _ = writeln!(text, "line {line}");
        }
    }
    text
}

/// Runs every queued file request, like the event loop and the worker service.
fn run_files(session: &mut Session) {
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
}

/// Writes `text` to `path` and reports the burst that names it.
fn outside_change(session: &mut Session, path: &Path, text: &str) {
    std::fs::write(path, text).expect("the file is writable");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a file name");
    burst(session, &[name]);
    run_files(session);
}

/// Returns the zero-based cursor line of one window.
fn line_of(session: &Session, window: WindowId) -> usize {
    session
        .windows()
        .state(window)
        .expect("the window exists")
        .cursor()
        .line()
        .get()
}

/// Returns whether the active buffer holds the file `name`.
fn shows(session: &Session, name: &str) -> bool {
    session
        .active_buffer()
        .path()
        .is_some_and(|path| path.ends_with(name))
}

fn toggle_follow(session: &mut Session) {
    press(session, ' ');
    type_keys(session, "gf");
}

#[test]
fn an_unfocused_follow_window_moves_and_the_other_window_keeps_its_view() {
    let (_directory, path, mut session) = opened_file("session-follow-two", "main.rs", &lines(&[]));
    let first = session.windows().focused_window();
    let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
    let second = session.windows().focused_window();
    assert_ne!(first, second);
    toggle_follow(&mut session);
    assert_eq!(session.follow_window.window(), Some(second));
    move_focus(&mut session, Command::FocusWindowLeft);
    assert_eq!(session.windows().focused_window(), first);
    type_keys(&mut session, "5G");
    let view = session.windows().state(first).expect("the window exists");

    outside_change(&mut session, &path, &lines(&[20]));
    assert_eq!(line_of(&session, second), 20, "the follow window moves");
    assert_eq!(
        session.windows().state(first),
        Some(view),
        "the other window keeps its cursor and its first visible row"
    );
    assert_eq!(
        session.follow_label(),
        Some((second, "follow 1".to_owned())),
        "a move by follow marks no change as seen"
    );
}

#[test]
fn a_focused_follow_window_waits_for_normal_mode_and_no_pending_key() {
    let (_directory, path, mut session) =
        opened_file("session-follow-wait", "main.rs", &lines(&[]));
    let window = session.windows().focused_window();
    toggle_follow(&mut session);

    press(&mut session, 'i');
    outside_change(&mut session, &path, &lines(&[10]));
    assert_eq!(line_of(&session, window), 0, "Insert mode holds the move");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(line_of(&session, window), 10, "Normal mode takes it");

    // An outside change ends a waiting operator, so a pending leader key
    // holds the move here.
    press(&mut session, ' ');
    outside_change(&mut session, &path, &lines(&[10, 15]));
    assert_eq!(line_of(&session, window), 10, "a pending key holds it");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(line_of(&session, window), 15);

    press(&mut session, ':');
    outside_change(&mut session, &path, &lines(&[3, 10, 15]));
    assert_eq!(line_of(&session, window), 15, "an open prompt holds it");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(line_of(&session, window), 3);
    assert!(
        !session.follow_window.is_paused(),
        "an input that moves nothing pauses nothing"
    );
}

#[test]
fn a_move_or_an_edit_of_the_user_pauses_and_space_gf_resumes_at_the_newest_change() {
    let (_directory, path, mut session) =
        opened_file("session-follow-pause", "main.rs", &lines(&[]));
    let window = session.windows().focused_window();
    toggle_follow(&mut session);
    type_keys(&mut session, "j");
    assert!(session.follow_window.is_paused());
    outside_change(&mut session, &path, &lines(&[12]));
    assert_eq!(line_of(&session, window), 1, "a paused window stays");
    assert_eq!(
        session.follow_label(),
        Some((window, "follow paused 1".to_owned()))
    );

    toggle_follow(&mut session);
    assert!(!session.follow_window.is_paused());
    assert_eq!(line_of(&session, window), 12, "the resume jumps");

    type_keys(&mut session, "dd");
    assert!(session.follow_window.is_paused(), "an edit pauses");
    toggle_follow(&mut session);
    assert_eq!(line_of(&session, window), 12);
    toggle_follow(&mut session);
    assert_eq!(
        session.follow_window.window(),
        None,
        "a second press ends follow"
    );
}

#[test]
fn a_followed_file_replaces_an_untouched_preview_buffer_and_keeps_a_touched_one() {
    let (directory, _path, mut session) =
        opened_file("session-follow-preview", "main.rs", "main\n");
    toggle_follow(&mut session);
    for name in ["one.rs", "two.rs", "three.rs"] {
        directory.write(name, "a\nb\n");
    }
    let loaded = |session: &Session, name: &str| {
        session
            .buffers()
            .find_path(&directory.path.join(name))
            .is_some()
    };

    burst(&mut session, &["one.rs"]);
    run_files(&mut session);
    assert!(shows(&session, "one.rs"));
    burst(&mut session, &["two.rs"]);
    run_files(&mut session);
    assert!(shows(&session, "two.rs"));
    assert!(!loaded(&session, "one.rs"), "the untouched preview closed");
    assert!(loaded(&session, "main.rs"), "a buffer of the user stays");

    // A move makes the preview a normal buffer, and it pauses follow.
    type_keys(&mut session, "j");
    toggle_follow(&mut session);
    burst(&mut session, &["three.rs"]);
    run_files(&mut session);
    assert!(shows(&session, "three.rs"));
    assert!(loaded(&session, "two.rs"), "a touched preview stays");

    // A deleted file shows nothing, and the window keeps its buffer.
    burst(&mut session, &["gone.rs"]);
    run_files(&mut session);
    assert!(shows(&session, "three.rs"));
    assert!(!loaded(&session, "gone.rs"));
}
