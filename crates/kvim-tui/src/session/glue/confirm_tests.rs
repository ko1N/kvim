//! Tests for the yes-or-no question of the session.

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_input::Command;
use kvim_settings::EditorSettings;
use kvim_terminal::{
    CellPosition, Key, KeyCode, PasteText, PointerAction, PointerButton, PointerWheel,
    PointerWheelDirection, TerminalEvent,
};
use kvim_workspace::temp::TempDir;

use crate::session::test_root;
use crate::session::types::RunState;

use super::*;
use crate::session::confirm::{OpenQuestion, YesNo};
use crate::session::test_support::*;

#[test]
fn confirmation_starts_on_safe_no_and_direct_keys_answer() {
    for (key, expected) in [('y', CONFIRMED), ('Y', CONFIRMED), ('n', ""), ('N', "")] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        assert_eq!(focused_answer(&session), Some(YesNo::No));
        assert_eq!(press(&mut session, key), Redraw::Needed);
        assert_eq!(message(&session), expected);
        assert_eq!(question(&session), "");
    }
}

#[test]
fn confirmation_pointer_uses_the_retained_non_zero_placement() {
    let mut session = Session::new(
        Rect::new(7, 3, 40, 10),
        EditorSettings::default(),
        test_root(workspace_root()),
    );
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(session.handle_event(motion(20, 8), NOW), Redraw::Skipped);
    assert_eq!(focused_answer(&session), Some(YesNo::No));

    let mut target = CellBuffer::empty(Rect::new(0, 0, 47, 13));
    session
        .confirmation
        .open
        .as_ref()
        .expect("the confirmation is open")
        .confirmation()
        .face
        .render(
            &mut target,
            Rect::new(7, 3, 40, 9),
            Rect::new(7, 3, 40, 9),
            kvim_ui::DialogStyles::default(),
            Style::default(),
        );
    let placement = session
        .confirmation
        .open
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("a successful frame publishes its exact placement");

    assert_eq!(placement.body_area.x, 7);
    assert_eq!(placement.body_area.y, 3);
    let yes = placement
        .choices
        .iter()
        .find(|choice| choice.identity == YesNo::Yes)
        .expect("the published placement names Yes")
        .area;
    let no = placement
        .choices
        .iter()
        .find(|choice| choice.identity == YesNo::No)
        .expect("the published placement names No")
        .area;

    assert_eq!(
        session.handle_event(motion(yes.x, yes.y), NOW),
        Redraw::Needed
    );
    assert_eq!(focused_answer(&session), Some(YesNo::Yes));
    assert_eq!(session.handle_event(click(no.x, no.y), NOW), Redraw::Needed);
    assert_eq!(
        question(&session),
        "",
        "a primary click on No closes safely"
    );

    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    session
        .confirmation
        .open
        .as_ref()
        .expect("the second confirmation is open")
        .confirmation()
        .face
        .render(
            &mut target,
            Rect::new(7, 3, 40, 9),
            Rect::new(7, 3, 40, 9),
            kvim_ui::DialogStyles::default(),
            Style::default(),
        );
    let yes = session
        .confirmation
        .open
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the second frame publishes a placement")
        .choices
        .into_iter()
        .find(|choice| choice.identity == YesNo::Yes)
        .expect("the published placement names Yes")
        .area;
    assert_eq!(
        session.handle_event(click(yes.right() - 1, yes.y), NOW),
        Redraw::Needed
    );
    assert_eq!(message(&session), CONFIRMED);
}

#[test]
fn confirmation_pointer_consumes_popup_background_and_outside_input() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    let _ = draw(&session);
    let placement = session
        .confirmation
        .open
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the frame publishes a placement");
    let focused = session.windows.focused_window();
    let before_view = session
        .windows
        .state(focused)
        .expect("the focused window has visible state");
    let cells = [
        CellPosition::new(placement.rail.x, placement.rail.y),
        CellPosition::new(placement.content.x, placement.popup.y),
        CellPosition::new(placement.popup.x.saturating_sub(1), placement.popup.y),
    ];

    for cell in cells {
        for action in [
            PointerAction::Motion,
            PointerAction::Press(PointerButton::Right),
            PointerAction::Release(PointerButton::Left),
            PointerAction::Drag(PointerButton::Left),
            PointerAction::Wheel(
                PointerWheel::new(PointerWheelDirection::Down, 1)
                    .expect("one wheel tick is bounded"),
            ),
        ] {
            assert_eq!(
                session.handle_event(pointer_action(cell.column(), cell.row(), action), NOW),
                Redraw::Skipped
            );
            assert_eq!(question(&session), "Delete one entry");
            assert_eq!(
                session.windows.state(focused),
                Some(before_view),
                "dialog input changes no background cursor or viewport"
            );
        }
    }
}

#[test]
fn confirmation_pointer_needs_a_current_successful_frame() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(session.handle_event(click(20, 5), NOW), Redraw::Skipped);
    assert_eq!(question(&session), "Delete one entry");

    let _ = draw(&session);
    let choice = session
        .confirmation
        .open
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the frame publishes a placement")
        .choices[0]
        .area;
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 60,
                rows: 15,
            },
            NOW,
        ),
        Redraw::Needed
    );
    assert!(
        session
            .confirmation
            .open
            .as_ref()
            .and_then(OpenQuestion::placement)
            .is_none(),
        "resize invalidates the old published placement"
    );
    assert_eq!(
        session.handle_event(click(choice.x, choice.y), NOW),
        Redraw::Skipped
    );
    assert_eq!(question(&session), "Delete one entry");
}

#[test]
fn a_too_small_confirmation_frame_publishes_no_pointer_placement() {
    let mut session = session(4, 3);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    let _ = draw(&session);
    assert!(
        session
            .confirmation
            .open
            .as_ref()
            .and_then(OpenQuestion::placement)
            .is_none()
    );
    assert_eq!(session.handle_event(click(1, 1), NOW), Redraw::Skipped);
    assert_eq!(question(&session), "Delete one entry");
}

#[test]
fn confirmation_navigation_and_enter_use_the_focused_choice() {
    for code in [KeyCode::Left, KeyCode::Up] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        assert_eq!(press_code(&mut session, code), Redraw::Needed);
        assert_eq!(focused_answer(&session), Some(YesNo::Yes));
        press_code(&mut session, KeyCode::Enter);
        assert_eq!(message(&session), CONFIRMED);
    }
    for code in [KeyCode::Right, KeyCode::Down] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        press_code(&mut session, KeyCode::Left);
        assert_eq!(press_code(&mut session, code), Redraw::Needed);
        assert_eq!(focused_answer(&session), Some(YesNo::No));
        press_code(&mut session, KeyCode::Enter);
        assert_eq!(message(&session), "");
    }
}

#[test]
fn confirmation_cancel_keys_choose_no() {
    for key in [Key::plain(KeyCode::Esc), Key::ctrl(KeyCode::Char('c'))] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        press_code(&mut session, KeyCode::Left);
        assert_eq!(
            session.handle_event(TerminalEvent::Key(key), NOW),
            Redraw::Needed
        );
        assert_eq!(message(&session), "");
        assert_eq!(question(&session), "");
    }
}

#[test]
fn open_confirmation_consumes_unknown_keys_paste_and_preserves_prompt() {
    let mut session = session(40, 10);
    press(&mut session, '/');
    type_keys(&mut session, "al");
    session.open_confirmation("Overwrite one entry", ConfirmedAction::Report);

    for code in [KeyCode::Tab, KeyCode::Backspace, KeyCode::PageDown] {
        assert_eq!(press_code(&mut session, code), Redraw::Skipped);
        assert_eq!(prompt_text(&session), "al");
        assert_eq!(question(&session), "Overwrite one entry");
    }
    let paste = PasteText::new("pasted").expect("the paste is bounded");
    assert_eq!(
        session.handle_event(TerminalEvent::Paste(paste), NOW),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "al");
    assert_eq!(question(&session), "Overwrite one entry");
    assert_eq!(
        session.handle_event(TerminalEvent::Unsupported, NOW),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "al");
    assert_eq!(question(&session), "Overwrite one entry");

    press(&mut session, 'n');
    assert_eq!(prompt_text(&session), "al");
    type_keys(&mut session, "pha");
    assert_eq!(prompt_text(&session), "alpha");
}

#[test]
fn resize_preserves_the_open_confirmation_and_safe_focus() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);

    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 60,
                rows: 15,
            },
            NOW,
        ),
        Redraw::Needed
    );
    assert_eq!(question(&session), "Delete one entry");
    assert_eq!(focused_answer(&session), Some(YesNo::No));
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(message(&session), "");
}

#[test]
fn a_second_question_is_refused_while_one_waits() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(
        session.open_confirmation("Delete two entries", ConfirmedAction::Report),
        ConfirmationRequest::Refused
    );
    press(&mut session, 'y');
    assert_eq!(message(&session), CONFIRMED);
}

#[test]
fn only_the_y_key_overwrites_a_changed_file() {
    // Whether the question is still open, and the text on the disk.
    for (key, open, disk) in [
        (KeyCode::Char('y'), false, "xalpha\n"),
        (KeyCode::Char('Y'), false, "xalpha\n"),
        (KeyCode::Char('n'), false, "changed outside\n"),
        (KeyCode::Esc, false, "changed outside\n"),
        (KeyCode::Enter, true, "changed outside\n"),
        (KeyCode::Char('x'), true, "changed outside\n"),
        (KeyCode::Char('h'), true, "changed outside\n"),
    ] {
        let (directory, mut session) = asked_session("overwrite-keys", "w");

        press_code(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(!question(&session).is_empty(), open, "{key:?}");
        assert_eq!(read(&directory, "a.txt"), disk, "{key:?}");
        let saved = disk == "xalpha\n";
        assert_eq!(session.buffer().is_modified(), !saved, "{key:?}");
        assert_eq!(session.buffer().to_string(), "xalpha\n", "{key:?}");
    }
}

#[test]
fn a_y_before_the_first_frame_of_the_question_writes_nothing() {
    let (directory, mut session) = hold_session("overwrite-undrawn");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "w");
    run_file_request(&mut session);

    key_before_the_frame(&mut session, 'y');

    assert!(session.take_file_request().is_none());
    assert!(!question(&session).is_empty());
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_second_change_behind_the_question_asks_again() {
    let (directory, mut session) = asked_session("overwrite-twice", "w");
    directory.write("a.txt", "a second, longer change\n");

    press(&mut session, 'y');
    run_file_request(&mut session);

    assert_eq!(
        question(&session),
        "a.txt changed on disk. Overwrite it? (y/n)"
    );
    assert_eq!(read(&directory, "a.txt"), "a second, longer change\n");
    let _ = draw(&session);
    press(&mut session, 'y');
    settle_saves(&mut session);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn keys_that_were_typed_before_the_question_run_after_its_answer() {
    let (directory, mut session) = hold_session("overwrite-held");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "wq");
    // Both keys arrive while the write runs, so neither one answers.
    type_keys(&mut session, "yy");
    run_file_request(&mut session);
    let _ = draw(&session);
    run_held(&mut session);
    assert!(!question(&session).is_empty());
    assert!(session.take_file_request().is_none());

    press(&mut session, 'n');
    run_held(&mut session);

    assert_eq!(question(&session), "");
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_write_quit_with_a_changed_file_acts_as_quit_after_the_answer() {
    // The answer, the windows before it, and the state after it.
    for (key, split, state, windows) in [
        ('y', false, RunState::Finished, 1),
        ('n', false, RunState::Running, 1),
        ('y', true, RunState::Running, 1),
        ('n', true, RunState::Running, 1),
    ] {
        let (directory, mut session) = hold_session("overwrite-wq");
        type_an_edit(&mut session);
        if split {
            let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
        }
        directory.write("a.txt", "changed outside\n");
        run_command(&mut session, "wq");
        run_file_request(&mut session);
        let _ = draw(&session);

        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{key} split {split}");
        assert_eq!(
            session.windows().window_count(),
            windows,
            "{key} split {split}"
        );
        let disk = if key == 'y' {
            "xalpha\n"
        } else {
            "changed outside\n"
        };
        assert_eq!(read(&directory, "a.txt"), disk, "{key} split {split}");
    }
}

#[test]
fn a_formatting_save_asks_and_then_writes_the_formatted_text() {
    let (directory, _path, mut session) = opened_file("overwrite-format", "a.json", "{}\n");
    type_an_edit(&mut session);
    directory.write("a.json", "changed outside\n");
    run_command(&mut session, "w");
    settle_saves(&mut session);
    assert_eq!(
        question(&session),
        "a.json changed on disk. Overwrite it? (y/n)"
    );
    let _ = draw(&session);

    press(&mut session, 'y');
    settle_saves(&mut session);

    assert_eq!(read(&directory, "a.json"), "x{ }\n");
    assert!(!session.buffer().is_modified());
}

#[test]
fn a_write_of_every_buffer_asks_for_the_changed_file_and_goes_on() {
    for (key, first_disk, note) in [
        ('y', "zone\n", "2 buffers written"),
        ('n', "changed outside\n", "1 buffer written"),
    ] {
        let directory = TempDir::new("overwrite-save-all");
        let first = directory.write("first.txt", "one\n");
        let second = directory.write("second.txt", "two\n");
        let mut session = file_session(&directory.path);
        let _ = open_file(&mut session, first);
        modify_active_buffer(&mut session);
        let _ = open_file(&mut session, second);
        modify_active_buffer(&mut session);
        directory.write("first.txt", "changed outside\n");

        let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
        run_file_request(&mut session);
        let _ = draw(&session);
        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(read(&directory, "first.txt"), first_disk, "{key}");
        assert_eq!(read(&directory, "second.txt"), "ztwo\n", "{key}");
        assert!(message(&session).contains(note), "{}", message(&session));
    }
}

#[test]
fn a_forced_write_replaces_a_changed_file_without_a_question() {
    let (directory, mut session) = hold_session("forced-write");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");

    run_command(&mut session, "w!");
    run_file_request(&mut session);

    assert_eq!(question(&session), "");
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}
