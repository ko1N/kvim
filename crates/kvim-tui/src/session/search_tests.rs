//! Tests for the search of the session.

use kvim_terminal::KeyCode;

use crate::session::test_support::*;

#[test]
fn a_search_without_a_match_reports_it_and_keeps_the_cursor() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, '/');
    type_keys(&mut session, "zeta");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(message(&session), "no match");
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn an_accepted_search_and_the_repeat_keys_each_record_one_jump() {
    let mut session = with_text(&["alpha", "beta", "alpha", "gamma", "alpha"]);
    type_keys(&mut session, "/alpha");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        session.cursor().line().get(),
        2,
        "the accepted query moves to the next match"
    );

    type_keys(&mut session, "n");
    assert_eq!(session.cursor().line().get(), 4);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        2,
        "`Ctrl-O` returns to the match that `n` left"
    );
    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "the next step returns to the line under the search prompt"
    );

    // `N` records its starting line as well.
    type_keys(&mut session, "N");
    assert_eq!(
        session.cursor().line().get(),
        4,
        "`N` wraps to the last match"
    );
    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the line that `N` left"
    );
}
