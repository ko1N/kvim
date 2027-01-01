//! Tests for the pure state transitions of the event loop.
//!
//! No test opens a terminal. The session receives normalized events and an
//! elapsed time, so every transition is deterministic.

use std::time::Duration;

use ratatui::layout::Rect;
use tokio_util::sync::CancellationToken;

use kvim_input::{Command, Mode, PromptKind};
use kvim_language::{Diagnostic, DiagnosticSeverity, DocumentPosition, SourceSpan};
use kvim_path::WorktreeRelativePath;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, PointerButton, PointerWheelDirection, TerminalEvent};
use kvim_workspace::FileRequest;
use kvim_workspace::temp::TempDir;

use crate::buffer_view::{WINBAR_ROWS, gutter_cells};
use crate::clipboard::SessionClipboard;
use crate::session::{Redraw, RunState, Session, test_root};

use crate::session::test_support::*;

#[test]
fn the_mode_follows_the_mode_commands_and_returns_with_escape() {
    let mut session = session(40, 10);
    assert_eq!(session.mode(), Mode::Normal);
    for (keys, expected) in [
        ("i", Mode::Insert),
        ("v", Mode::Visual),
        ("V", Mode::VisualLine),
    ] {
        type_keys(&mut session, keys);
        assert_eq!(session.mode(), expected, "`{keys}` must reach {expected}");
        press_code(&mut session, KeyCode::Esc);
        assert_eq!(session.mode(), Mode::Normal);
    }
}

#[test]
fn only_a_visible_change_requests_a_new_frame() {
    let mut session = session(40, 10);
    // A resize to the same size changes no rectangle.
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 40,
                rows: 10
            },
            NOW
        ),
        Redraw::Skipped
    );
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 30,
                rows: 8
            },
            NOW
        ),
        Redraw::Needed
    );
    // A pending sequence shows nothing until the which-key delay passes.
    assert_eq!(press(&mut session, 'g'), Redraw::Skipped);
    assert_eq!(press(&mut session, 'g'), Redraw::Needed);
}

#[test]
fn the_which_key_deadline_is_the_only_time_driven_change() {
    let mut session = session(60, 20);
    assert_eq!(session.next_deadline(), None, "no sequence is pending");

    press(&mut session, ' ');
    assert_eq!(
        session.next_deadline(),
        Some(WHICH_KEY_DELAY),
        "the loop wakes when the overlay appears"
    );
    assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Needed);
    assert_eq!(
        session.next_deadline(),
        None,
        "the overlay is visible, and the sequence itself never expires"
    );
    // The sequence survives every later tick, so the user keeps reading.
    assert_eq!(session.tick(Duration::from_secs(3_600)), Redraw::Skipped);
    press(&mut session, 'q');
    assert_eq!(
        session.run_state(),
        RunState::Finished,
        "the late key still completes `Space q`"
    );
}

#[test]
fn backspace_steps_the_which_key_overlay_back_one_level() {
    let mut session = session(60, 20);
    press(&mut session, ' ');
    session.tick(WHICH_KEY_DELAY);
    let leader = which_key_labels(&session);
    assert!(leader.contains(&"w".to_owned()), "the leader hints `w`");

    press(&mut session, 'w');
    assert_eq!(
        which_key_labels(&session),
        vec!["a".to_owned(), "q".to_owned(), "w".to_owned()],
        "the write group hints its three commands"
    );

    // The first step back returns to the leader level, and the overlay stays
    // visible without a second which-key delay.
    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert_eq!(
        session.resolver.pending_keys(),
        [Key::plain(KeyCode::Char(' '))]
    );
    assert_eq!(which_key_labels(&session), leader);

    // The second step back removes the last key, so the overlay closes.
    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert!(session.resolver.pending_keys().is_empty());
    assert!(session.visible().which_key.is_none());
    assert!(
        !session.buffer().is_modified(),
        "a step back runs no command of the level behind it"
    );
}

#[test]
fn backspace_steps_back_only_while_a_which_key_sequence_is_pending() {
    // The step back routes on the pending sequence, not on the mode, so every
    // other owner of `Backspace` keeps the key.
    let mut session = session(60, 20);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    assert!(session.resolver.pending_keys().is_empty());

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(session.buffer().to_string(), "alph\n");
}

#[test]
fn escape_closes_the_which_key_overlay_and_runs_no_command() {
    let mut session = session(60, 20);
    press(&mut session, ' ');
    press(&mut session, 'w');
    session.tick(WHICH_KEY_DELAY);
    assert!(session.visible().which_key.is_some());

    press_code(&mut session, KeyCode::Esc);
    assert!(session.resolver.pending_keys().is_empty());
    assert!(session.visible().which_key.is_none());
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "the escape runs no command of the level behind it"
    );
    assert!(!session.buffer().is_modified());
}

#[test]
fn host_owned_which_key_has_no_internal_deadline_or_rows() {
    let mut session = session(60, 20).with_embedded_which_key(false);

    press(&mut session, ' ');
    assert_eq!(session.next_deadline(), None);
    assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Skipped);
    assert!(session.visible().which_key.is_none());
    press(&mut session, 'q');
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn unsupported_input_resets_every_pending_grammar_phase() {
    // A rejected chord must never run the binding of its unmodified key, so
    // the pending count and the pending operator both end here.
    let mut session = with_text(&["alpha beta", "gamma delta", "epsilon zeta"]);
    type_keys(&mut session, "2d");

    let _ = session.handle_event(TerminalEvent::Unsupported, NOW);

    // The operator is gone, so `d` opens a new one and `d` completes it. One
    // line leaves the buffer, not the two that the abandoned count named.
    type_keys(&mut session, "dd");
    assert_eq!(session.buffer().to_string(), "gamma delta\nepsilon zeta\n");
}

#[test]
fn unsupported_input_changes_no_text_and_no_mode() {
    let mut session = with_text(&["alpha"]);
    press(&mut session, 'i');

    assert_eq!(
        session.handle_event(TerminalEvent::Unsupported, NOW),
        Redraw::Skipped
    );
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_cancel_key_hides_the_overlay_and_keeps_the_mode() {
    for cancel in [
        TerminalEvent::Key(Key::plain(KeyCode::Esc)),
        TerminalEvent::Key(Key::ctrl(KeyCode::Char('c'))),
    ] {
        let mut session = session(60, 20);
        press(&mut session, 'v');
        type_keys(&mut session, " ");
        assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Needed);
        assert_eq!(session.next_deadline(), None);

        assert_eq!(session.handle_event(cancel.clone(), NOW), Redraw::Needed);
        assert_eq!(
            session.mode(),
            Mode::Visual,
            "a cancel of pending input keeps the mode"
        );
        // A second cancel leaves the mode, because no input is pending.
        session.handle_event(cancel, NOW);
        assert_eq!(session.mode(), Mode::Normal);
    }
}

#[test]
fn the_visual_modes_switch_between_each_other_and_keep_the_anchor() {
    let control_v = TerminalEvent::Key(Key::ctrl(KeyCode::Char('v')));
    let cases: [(&str, Mode); 9] = [
        ("v", Mode::Visual),
        ("vV", Mode::VisualLine),
        ("vv", Mode::Normal),
        ("vVv", Mode::Visual),
        ("vVV", Mode::Normal),
        ("V", Mode::VisualLine),
        ("Vv", Mode::Visual),
        ("VV", Mode::Normal),
        ("vVvV", Mode::VisualLine),
    ];
    for (keys, expected) in cases {
        let mut session = with_text(&["alpha beta", "gamma delta"]);
        type_keys(&mut session, "jll");
        type_keys(&mut session, keys);
        assert_eq!(session.mode(), expected, "`{keys}` must reach {expected}");
    }

    // `Ctrl-V` completes the matrix and repeats into Normal mode.
    let mut session = with_text(&["alpha beta", "gamma delta"]);
    type_keys(&mut session, "v");
    session.handle_event(control_v.clone(), NOW);
    assert_eq!(session.mode(), Mode::VisualBlock);
    type_keys(&mut session, "V");
    assert_eq!(session.mode(), Mode::VisualLine);
    session.handle_event(control_v.clone(), NOW);
    assert_eq!(session.mode(), Mode::VisualBlock);
    session.handle_event(control_v, NOW);
    assert_eq!(session.mode(), Mode::Normal);

    // The anchor survives the switch: the selection still starts where `v` did.
    let mut session = with_text(&["alpha beta", "gamma delta"]);
    type_keys(&mut session, "vlll");
    let before = selection(&session).expect("a Visual mode always holds a selection");
    type_keys(&mut session, "V");
    let after = selection(&session).expect("a Visual mode always holds a selection");
    assert_ne!(
        std::mem::discriminant(&before),
        std::mem::discriminant(&after),
        "only the shape of the selection changes"
    );
    type_keys(&mut session, "v");
    assert_eq!(
        selection(&session),
        Some(before),
        "the anchor and the cursor return the original selection"
    );
}

#[test]
fn an_exhausted_history_reports_instead_of_changing_the_buffer() {
    let mut session = session(40, 10);
    press(&mut session, 'u');
    assert_eq!(message(&session), "no further change");
    assert_eq!(session.buffer().to_string(), "\n");
}

#[test]
fn a_terminal_resize_keeps_every_window_identity() {
    let mut session = session(80, 24);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let before = session.windows().window_ids();

    session.handle_event(
        TerminalEvent::Resize {
            columns: 50,
            rows: 12,
        },
        NOW,
    );
    assert_eq!(session.windows().window_ids(), before);
    assert_eq!(session.area(), Rect::new(0, 0, 50, 12));
}

#[test]
fn the_viewport_follows_the_text_area_instead_of_the_window_rectangle() {
    let mut session = session(40, 12);
    press(&mut session, 'i');
    for index in 0..40 {
        if index > 0 {
            press_code(&mut session, KeyCode::Enter);
        }
        type_keys(&mut session, &format!("line{index}"));
    }
    press_code(&mut session, KeyCode::Esc);

    // The terminal holds twelve rows: one winbar, nine text rows, one
    // statusline, and one message line. The viewport must report the nine text
    // rows, so the scroll margin applies to the cells that the reader sees.
    let window = session.windows().focused_window();
    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window is always visible");
    assert_eq!(viewport.height_rows().get(), 9);
    assert_eq!(
        viewport.width_cells().get(),
        34,
        "the gutter takes five cells and the scrollbar takes one cell"
    );
    // The cursor sits on the last line, so the view keeps it visible.
    assert!(viewport.first_line() + 9 > 39);
}

#[test]
fn status_summarizes_diagnostics_by_semantic_severity() {
    let diagnostic = |severity| Diagnostic {
        span: SourceSpan::new(DocumentPosition::new(0, 0), DocumentPosition::new(0, 1)),
        severity,
        message: "status test".to_owned(),
        source: "test".to_owned(),
    };
    let diagnostics = [
        diagnostic(DiagnosticSeverity::Error),
        diagnostic(DiagnosticSeverity::Warning),
        diagnostic(DiagnosticSeverity::Information),
        diagnostic(DiagnosticSeverity::Hint),
        diagnostic(DiagnosticSeverity::Error),
    ];

    assert_eq!(
        super::diagnostic_summary(&diagnostics),
        super::EditorDiagnosticSummary {
            errors: 2,
            warnings: 1,
            information: 1,
            hints: 1,
        }
    );
}

#[test]
fn every_window_paints_its_own_buffer_and_only_the_focused_one_holds_the_cursor() {
    let directory = TempDir::new("session-splits");
    let first = directory.write("first.rs", "fn first() {}\n");
    let second = directory.write("second.rs", "fn second() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(first);
    run_file_request(&mut session);
    let left = session.windows().focused_window();
    let left_buffer = session.active();

    // `Ctrl-Enter` splits with the adaptive rule and focuses the new window.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    assert_ne!(left, right);

    session.open_path(second);
    run_file_request(&mut session);
    let right_buffer = session.active();
    assert_ne!(left_buffer, right_buffer);
    assert_eq!(session.windows().buffer(left), Some(left_buffer));
    assert_eq!(session.windows().buffer(right), Some(right_buffer));

    // The focus moves back, and the editing state follows the focused window.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(
        session.active(),
        left_buffer,
        "a key must change the buffer that the focused window shows"
    );
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn first() {}\n");
}

#[test]
fn two_windows_on_one_buffer_scroll_independently() {
    let (mut session, left, right) = split_session(200);
    assert_eq!(first_line(&session, left), 0);
    assert_eq!(first_line(&session, right), 0);

    // The focused window scrolls to the buffer end.
    press(&mut session, 'G');
    let scrolled = first_line(&session, right);
    assert!(scrolled > 0, "the focused window followed its cursor");
    assert_eq!(
        first_line(&session, left),
        0,
        "the untouched window keeps its first visible line"
    );
    assert_eq!(
        cursor_line(&session, left),
        0,
        "the untouched window keeps its cursor"
    );

    // The focus returns to the left window, and both windows stay where they
    // were.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(first_line(&session, left), 0);
    assert_eq!(first_line(&session, right), scrolled);
    assert_eq!(cursor_line(&session, right), 199);

    // A move in the left window moves no other window.
    type_keys(&mut session, "10j");
    assert_eq!(cursor_line(&session, left), 10);
    assert_eq!(cursor_line(&session, right), 199);
    assert_eq!(first_line(&session, right), scrolled);
}

#[test]
fn two_windows_on_two_buffers_scroll_independently() {
    let directory = TempDir::new("session-window-cursors");
    let first = directory.write("first.rs", &"first\n".repeat(200));
    let second = directory.write("second.rs", &"second\n".repeat(200));
    let mut session = file_session(&directory.path);

    session.open_path(first);
    run_file_request(&mut session);
    let left = session.windows().focused_window();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    session.open_path(second);
    run_file_request(&mut session);
    assert_ne!(
        session.windows().buffer(left),
        session.windows().buffer(right),
        "the two windows show two buffers"
    );

    press(&mut session, 'G');
    let scrolled = first_line(&session, right);
    assert!(scrolled > 0);
    assert_eq!(
        first_line(&session, left),
        0,
        "the window of the other buffer did not scroll"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(
        session.active_buffer().name(),
        "first.rs",
        "the focus move follows the buffer of its window"
    );
    assert_eq!(cursor_line(&session, left), 0);
    assert_eq!(first_line(&session, right), scrolled);
}

#[test]
fn a_new_split_copies_the_cursor_and_the_viewport_of_its_source() {
    let (mut session, _, right) = split_session(200);
    press(&mut session, 'G');
    let line = cursor_line(&session, right);
    assert!(first_line(&session, right) > 0);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let created = session.windows().focused_window();
    assert_ne!(created, right);
    assert_eq!(
        cursor_line(&session, created),
        line,
        "the new window opens at the cursor of its source"
    );
    // The split halves the height of the source window, so both windows
    // reconcile to the same smaller view.
    assert_eq!(
        first_line(&session, created),
        first_line(&session, right),
        "the new window opens at the view of its source"
    );
    assert!(
        first_line(&session, created) > 0,
        "the new window did not return to the buffer start"
    );
}

#[test]
fn closing_a_window_discards_its_cursor() {
    let (mut session, left, right) = split_session(200);
    press(&mut session, 'G');
    assert!(first_line(&session, right) > 0);

    type_keys(&mut session, " q");
    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(
        first_line(&session, left),
        0,
        "the surviving window keeps its own view"
    );
    assert!(
        session.windows().state(right).is_none(),
        "the closed window discarded its view"
    );
}

#[test]
fn a_reported_deadline_always_reaches_a_transition_that_clears_it() {
    // The event loop runs one catch-up transition for a deadline that already
    // passed. A deadline that no transition can clear would keep the loop out of
    // its wait, and the editor would stop serving input. Every reported deadline
    // must therefore disappear after one tick.
    for keys in ["5", "12", " ", "5 ", "g", "5g", "z"] {
        let mut session = session(60, 20);
        type_keys(&mut session, keys);
        let Some(deadline) = session.next_deadline() else {
            continue;
        };
        session.tick(deadline);
        assert_eq!(
            session.next_deadline(),
            None,
            "the tick after the deadline of `{keys}` must clear it"
        );
    }
}

#[test]
fn a_pending_count_reports_no_deadline_at_all() {
    let mut session = session(60, 20);
    press(&mut session, '5');
    assert_eq!(
        session.next_deadline(),
        None,
        "a pending count shows no overlay, so the loop waits for the next key"
    );
    // The count still reaches the command that follows it.
    press(&mut session, 'j');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "the buffer holds one line"
    );
    assert_eq!(session.mode(), Mode::Normal);
}

#[path = "session_random_tests.rs"]
mod random;

#[test]
fn a_key_that_names_no_target_aborts_the_operator() {
    for tail in ["xj", "xG"] {
        let mut session = operator_session();
        type_keys(&mut session, "d");
        type_keys(&mut session, tail);
        assert_eq!(session.buffer().to_string(), OPERATOR_TEXT, "d{tail}");
    }

    let mut session = operator_session();
    type_keys(&mut session, "dx");
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_count_above_the_maximum_runs_as_the_maximum() {
    let mut session = operator_session();
    type_keys(&mut session, "d99999999999j");
    assert_eq!(session.buffer().to_string(), "\n");
}

#[test]
fn a_down_arrow_completes_a_delete_as_j_does() {
    let mut session = operator_session();
    type_keys(&mut session, "d");
    press_code(&mut session, KeyCode::Down);
    assert_eq!(session.buffer().to_string(), "c\nd\n");
}

#[test]
fn a_pointer_press_or_wheel_aborts_the_operator() {
    let area = {
        let session = operator_session();
        let windows = session.windows();
        windows
            .layout()
            .area(windows.focused_window())
            .expect("the window is visible")
    };
    let (column, row) = (area.x + 6, area.y + 2);
    for event in [
        click(column, row),
        pointer_button(column, row, PointerButton::Right),
        wheel(column, row, PointerWheelDirection::Down),
    ] {
        let mut session = operator_session();
        type_keys(&mut session, "d");
        let _ = session.handle_event(event.clone(), NOW);
        type_keys(&mut session, "j");
        assert_eq!(session.buffer().to_string(), OPERATOR_TEXT, "{event:?}");
    }
}

#[test]
fn a_paste_aborts_the_operator() {
    let mut session = operator_session();
    type_keys(&mut session, "d");
    let _ = paste(&mut session, "zz");
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn an_operator_does_not_survive_a_prompt_or_a_host_cancel() {
    let mut prompted = operator_session();
    type_keys(&mut prompted, "d");
    let _ = prompted.open_prompt(PromptKind::Search);
    press_code(&mut prompted, KeyCode::Esc);
    type_keys(&mut prompted, "j");
    assert_eq!(prompted.buffer().to_string(), OPERATOR_TEXT);

    let mut cancelled = operator_session();
    type_keys(&mut cancelled, "d");
    let _ = cancelled.cancel_pending(NOW);
    type_keys(&mut cancelled, "j");
    assert_eq!(cancelled.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn an_operator_does_not_survive_a_window_change() {
    let mut session = operator_session();
    press_ctrl_code(&mut session, KeyCode::Enter);
    let right = session.windows().focused_window();
    type_keys(&mut session, "d");
    press_ctrl(&mut session, 'h');
    press_ctrl(&mut session, 'h');
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
    assert_ne!(session.windows().focused_window(), right, "the focus moved");
}

#[test]
fn an_operator_does_not_survive_a_buffer_switch() {
    let (directory, _path, mut session) = opened_file("session-operator-switch", "a.txt", "a\nb\n");
    directory.write("b.txt", "one two\n");
    type_keys(&mut session, "d");
    let _ = session.open(WorktreeRelativePath::new("b.txt").expect("the path is relative"));
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "one two\n");

    type_keys(&mut session, "w");
    assert_eq!(session.buffer().to_string(), "one two\n");
}

#[test]
fn an_operator_does_not_survive_a_background_reload() {
    let (directory, path, mut session) = opened_file("session-operator-reload", "a.txt", "a\nb\n");
    type_keys(&mut session, "d");
    std::fs::write(&path, "one\ntwo\nthree\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), "one\ntwo\nthree\n");
}

#[test]
fn a_host_command_completes_an_operator() {
    let mut session = operator_session();
    let _ = session.apply_command(Command::DeleteOverMotion, None, Some('a'), NOW);
    let _ = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(session.buffer().to_string(), "c\nd\n");
    type_keys(&mut session, "\"aP");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_view_only_instance_refuses_the_operator_and_keeps_the_next_motion() {
    let mut session = operator_session().with_access(crate::embed::EditorAccess::ViewOnly);
    let refused = session.apply_command(Command::DeleteOverMotion, None, None, NOW);
    assert_eq!(refused.refusal(), Some(crate::embed::Refusal::ViewOnly));
    let moved = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(moved.refusal(), None);
    assert_eq!(session.cursor().line().get(), 1);
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_host_save_interrupts_an_operator_and_runs() {
    let (_directory, _path, mut session) = opened_file("session-operator-save", "a.txt", "a\nb\n");
    let _ = session.apply_command(Command::DeleteOverMotion, None, None, NOW);
    let _ = session.apply_command(Command::SaveBuffer, None, None, NOW);
    assert!(session.take_file_request().is_some(), "the save is queued");

    let _ = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(session.cursor().line().get(), 1);
    assert_eq!(session.buffer().to_string(), "a\nb\n");
}
#[test]
fn a_resize_takes_no_key_until_the_new_frame() {
    let directory = TempDir::new("session-question-resize");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let _ = draw(&session);

    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: 100,
            rows: 6,
        },
        NOW,
    );
    key_before_the_frame(&mut session, 'd');
    run_recovery_work(&mut session);

    holds_texts(&directory, &["recovered\n"]);
    assert!(asks(&session));
}

#[test]
fn a_wheel_in_insert_mode_keeps_the_cursor_behind_the_last_character() {
    let lines = vec!["abc"; 40];
    let mut session = with_text(&lines);
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    // The cursor line stays visible, so the wheel moves no cursor.
    type_keys(&mut session, "9jA");
    let _ = session.handle_event(wheel(x, y, PointerWheelDirection::Down), NOW);
    assert_eq!(
        (
            session.cursor().line().get(),
            session.cursor().column().get()
        ),
        (9, 3)
    );
    press_code(&mut session, KeyCode::Esc);
}

#[test]
fn dot_keeps_the_last_change_across_a_buffer_switch() {
    let (_directory, mut session, a, b) = two_files("repeat-switch");
    mark(&mut session, "X");
    let _ = session.switch_to(b);
    press(&mut session, '.');
    assert_eq!(text_of(&session, a), "Xalpha\n");
    assert_eq!(text_of(&session, b), "Xbeta\n");
}

#[test]
fn a_paste_above_the_bound_of_one_text_is_refused_with_a_message() {
    let (_directory, _path, mut session) = opened_file("session-paste-big", "main.rs", "one\n");
    press(&mut session, 'i');
    let text = "x".repeat(21 * 1024 * 1024);
    let paste = kvim_terminal::PasteText::new(&text).expect("a paste has no bound of its own");
    let _ = session.handle_event(TerminalEvent::Paste(paste), NOW);

    assert_eq!(session.buffer().to_string(), "one\n");
    assert_eq!(
        message(&session),
        "the command would add more text than one change holds; nothing changed"
    );
}

#[test]
fn a_count_of_nine_digits_runs_without_a_hang() {
    let (_directory, _path, mut session) = opened_file("session-huge-count", "main.rs", "one\n");
    type_keys(&mut session, "999999999ix");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "xone\n",
        "the repeats were refused"
    );
    type_keys(&mut session, "999999999l");
    assert_eq!(session.status().cursor.column().get(), 3);
}

#[test]
fn a_put_above_the_register_limit_names_the_register() {
    let (_directory, _path, mut session) = opened_file("session-put-register", "main.rs", "one\n");
    type_keys(&mut session, "yy");
    type_keys(&mut session, "999999999p");
    assert_eq!(
        message(&session),
        "the register would pass its size limit; nothing changed"
    );
    assert_eq!(session.buffer().to_string(), "one\n");
}
