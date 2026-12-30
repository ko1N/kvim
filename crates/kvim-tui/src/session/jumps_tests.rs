//! Tests for the jump list of the session.

use kvim_terminal::{Key, KeyCode, TerminalEvent};

use crate::session::test_support::*;

#[test]
fn a_backward_jump_without_a_recorded_position_reports_the_end_of_the_list() {
    let mut session = with_text_and_no_jump(&["one", "two"]);
    assert_eq!(session.cursor().line().get(), 1);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('o'))), NOW);
    assert_eq!(
        session.cursor().line().get(),
        1,
        "an empty list moves no cursor"
    );
    assert!(
        message(&session).contains("no older position"),
        "the empty list names the end that it reached: {}",
        message(&session)
    );
}

#[test]
fn a_recorded_line_past_the_end_of_the_buffer_clamps_to_the_last_line() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    type_keys(&mut session, "jjjj");
    session.record_jump();

    // The buffer shrinks under the recorded position. The editor adjusts no
    // recorded position while the user types, so the step clamps instead.
    type_keys(&mut session, "gg");
    type_keys(&mut session, "dddddd");
    let last = session.buffer().line_count() - 1;
    assert!(
        last < 4,
        "the buffer holds fewer lines than the record names"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('o'))), NOW);
    assert_eq!(
        session.cursor().line().get(),
        last,
        "the recorded line clamps to the last line of the buffer"
    );
}

#[test]
fn the_first_line_and_last_line_motions_each_record_one_jump() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    assert_eq!(session.cursor().line().get(), 0);

    type_keys(&mut session, "G");
    assert_eq!(session.cursor().line().get(), 4);
    type_keys(&mut session, "gg");
    assert_eq!(session.cursor().line().get(), 0);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        4,
        "`Ctrl-O` returns to the line that `gg` left"
    );
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Tab` returns to the target of `gg`"
    );
}

#[test]
fn the_matching_bracket_motion_records_one_jump() {
    let mut session = with_text(&["(", "alpha", ")"]);
    assert_eq!(session.cursor().line().get(), 0);

    type_keys(&mut session, "%");
    assert_eq!(
        session.cursor().line().get(),
        2,
        "`%` reaches the matching bracket"
    );

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the opening bracket"
    );
}

#[test]
fn a_word_motion_and_a_half_page_motion_record_no_jump() {
    let lines: Vec<&str> = vec!["alpha beta"; 30];
    let mut session = with_text_and_no_jump(&lines);
    assert_eq!(session.cursor().line().get(), 29);

    // Vim treats neither motion as a jump, so neither records a position.
    type_keys(&mut session, "b");
    press_ctrl(&mut session, 'u');
    let reached = session.cursor().line().get();
    assert!(reached < 29, "the half-page motion moved the cursor");

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        reached,
        "neither motion recorded a position, so nothing moves"
    );
    assert!(
        message(&session).contains("no older position"),
        "the empty list names the end that it reached: {}",
        message(&session)
    );
}

#[test]
fn a_jump_motion_that_completes_an_operator_records_no_jump() {
    let mut session = with_text_and_no_jump(&["one", "two", "three", "four"]);
    type_keys(&mut session, "kk");
    assert_eq!(session.cursor().line().get(), 1);

    // `dG` deletes to the end of the buffer. The motion serves the operator, so
    // it moves nothing on its own and records nothing, exactly as in Vim.
    type_keys(&mut session, "dG");
    assert_eq!(session.buffer().to_string(), "one\n");

    press_ctrl(&mut session, 'o');
    assert!(
        message(&session).contains("no older position"),
        "the operator target recorded nothing: {}",
        message(&session)
    );
}
