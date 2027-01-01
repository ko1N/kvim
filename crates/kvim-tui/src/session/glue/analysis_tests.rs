//! Tests for the syntax analysis of the session.

use tokio_util::sync::CancellationToken;

use kvim_terminal::KeyCode;

use super::*;
use crate::session::test_support::*;

#[test]
fn an_accepted_analysis_reaches_the_view_and_an_obsolete_one_is_rejected() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
    assert_eq!(highlights(&session), 0, "no result is accepted yet");

    let request = session
        .take_analysis_request()
        .expect("a Rust buffer needs one analysis");
    assert_eq!(request.buffer(), Some(session.active()));
    assert!(
        session.take_analysis_request().is_none(),
        "one analysis runs at a time"
    );
    let obsolete = request.run(&CancellationToken::new());

    // One edit moves the buffer past the version that the job read.
    press(&mut session, 'o');
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.apply_analysis_result(obsolete),
        Redraw::Skipped,
        "an obsolete buffer version changes nothing"
    );
    assert_eq!(
        highlights(&session),
        0,
        "an obsolete result enters no cache"
    );

    // The next job reads the current version, so its spans reach the view.
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
    assert!(highlights(&session) > 0);
    assert!(
        session.take_analysis_request().is_none(),
        "the accepted result already describes the current version"
    );
}

#[test]
fn a_failed_analysis_is_not_asked_for_again_until_the_text_changes() {
    let (_directory, mut session) = opened("main.rs", "fn f() {}\n");

    let request = session
        .take_analysis_request()
        .expect("the Rust buffer asks for one analysis");
    // The parser returned no tree, which is a failure of this text and no
    // cancellation.
    let mut failed = request.run(&CancellationToken::new());
    failed.outcome = Err(kvim_language::AnalysisError::ParseFailure);
    assert_eq!(
        session.apply_analysis_result(failed),
        Redraw::Skipped,
        "the failure paints nothing"
    );
    assert_eq!(highlights(&session), 0);
    for _ in 0..3 {
        assert!(
            session.take_analysis_request().is_none(),
            "the same text fails the same way, so no second job starts"
        );
    }

    // A changed text is a new question, and its failure is again the last.
    press(&mut session, 'o');
    press_code(&mut session, KeyCode::Esc);
    let request = session
        .take_analysis_request()
        .expect("the changed buffer asks for one analysis");
    let mut failed = request.run(&CancellationToken::new());
    failed.outcome = Err(kvim_language::AnalysisError::ParseFailure);
    let _ = session.apply_analysis_result(failed);
    assert!(session.take_analysis_request().is_none());
}

#[test]
fn an_analysis_that_ends_without_a_result_is_not_asked_for_again() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
    press(&mut session, 'o');
    press_code(&mut session, KeyCode::Esc);
    let _running = session
        .take_analysis_request()
        .expect("the changed buffer asks for one analysis");

    // The job passed its deadline. The spans of the older text go away.
    assert_eq!(session.fail_analysis_request(), Redraw::Needed);
    assert_eq!(highlights(&session), 0);
    assert!(session.take_analysis_request().is_none());

    // A cancelled job says nothing about its text, so it runs again.
    press(&mut session, 'o');
    press_code(&mut session, KeyCode::Esc);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let request = session
        .take_analysis_request()
        .expect("the changed buffer asks for one analysis");
    let _ = session.apply_analysis_result(request.run(&cancelled));
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
}

#[test]
fn a_buffer_without_an_adapter_needs_no_analysis_and_stays_editable() {
    let (_directory, mut session) = opened("notes.txt", "plain text\n");
    assert!(session.take_analysis_request().is_none());
    assert_eq!(highlights(&session), 0);

    press(&mut session, 'i');
    type_keys(&mut session, "more ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "more plain text\n");
}

#[test]
fn an_analysis_walks_the_shown_lines_and_a_scroll_walks_the_kept_tree() {
    let text: String = (0..300)
        .map(|index| format!("fn f{index}() {{}}\n"))
        .collect();
    let (_directory, mut session) = opened("main.rs", &text);
    resize(&mut session, 80, 20);
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
    let last_line = |session: &Session| {
        session
            .visible()
            .highlights(session.active())
            .iter()
            .map(|span| span.line)
            .max()
            .expect("the shown lines carry spans")
    };
    assert!(
        last_line(&session) < 60,
        "the walk visits the shown lines and one screen below them"
    );
    assert!(
        session.take_analysis_request().is_none(),
        "the walked lines cover the window"
    );

    // A jump to the end leaves the walked lines, so a walk of the same
    // revision colors the new lines.
    press(&mut session, 'G');
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
    assert_eq!(last_line(&session), 299);
    assert!(session.take_analysis_request().is_none());
}
