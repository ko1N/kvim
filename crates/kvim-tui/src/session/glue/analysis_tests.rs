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

/// The line engine of the session (`docs/large-files.md`).
#[cfg(all(feature = "engine-syntect", feature = "grammar-rust"))]
mod line_engine {
    use ratatui::style::Modifier;

    use kvim_core::PAGE_BYTES;

    use super::*;
    use crate::session::large_file::{LargeJob, LargeResult};
    use crate::session::waiting::WAIT_NOTICE_DELAY;

    /// Rust lines of about 50 bytes.
    fn rust_lines(lines: usize) -> String {
        (0..lines)
            .map(|line| format!("fn item_{line:06}() -> u32 {{ {line} }} // note\n"))
            .collect()
    }

    /// Opens `content` as a large Rust file and loads its complete index.
    fn open_large_rust(content: &str) -> (kvim_workspace::temp::TempDir, Session) {
        let directory = kvim_workspace::temp::TempDir::new("session-line-colors");
        let path = directory.write("large.rs", content);
        let mut session = file_session(&directory.path);
        session.env.settings.files.large_file_bytes = 1024;
        session.open_path(path);
        run_file_request(&mut session);
        assert!(session.buffer().is_large());
        while let Some(job) = session
            .take_large_index_job()
            .or_else(|| session.take_large_pin_job())
        {
            let _ = session.apply_large_result(job.run(&CancellationToken::new()));
        }
        (directory, session)
    }

    fn run_colors(session: &mut Session) -> Redraw {
        let job = session
            .take_line_color_job()
            .expect("the view needs line colors");
        assert!(matches!(job, LargeJob::Colors(_)));
        assert!(
            session.take_line_color_job().is_none(),
            "one job runs at a time"
        );
        let LargeResult::Colors(result) = job.run(&CancellationToken::new()) else {
            unreachable!("a color job answers colors");
        };
        session.apply_line_colors(*result)
    }

    fn italic_cells(session: &Session) -> usize {
        let buffer = draw(session);
        buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::ITALIC))
            .count()
    }

    #[test]
    fn a_large_file_takes_the_line_colors_of_its_view() {
        let (_directory, mut session) = open_large_rust(&rust_lines(3 * PAGE_BYTES / 50));
        assert!(
            session.take_analysis_request().is_none(),
            "a large file has no syntax tree"
        );
        let plain = italic_cells(&session);
        assert_eq!(run_colors(&mut session), Redraw::Needed);
        assert!(highlights(&session) > 0);
        assert!(
            italic_cells(&session) > plain,
            "the keywords render in italics"
        );
        assert!(
            session.take_line_color_job().is_none(),
            "the colors cover the view"
        );
    }

    #[test]
    fn an_edit_keeps_the_states_in_front_of_it_and_a_new_job_follows() {
        // A page holds about 32 of these lines, so a view passes page starts.
        // The words are short, because the engine is slow on a long word.
        let wide = "x ".repeat(1_000);
        let content: String = (0..200)
            .map(|line| format!("fn item_{line:03}() {{}} // {wide}\n"))
            .collect();
        let (_directory, mut session) = open_large_rust(&content);
        let _ = run_colors(&mut session);
        let kept = |session: &Session| {
            session.analysis.buffers[&session.active()]
                .lines
                .kept_states()
        };
        assert!(kept(&session) >= 1, "the job passed a page start");
        let before = kept(&session);
        for _ in 0..45 {
            press(&mut session, 'j');
            while let Some(job) = session.take_large_pin_job() {
                let _ = session.apply_large_result(job.run(&CancellationToken::new()));
            }
        }
        assert_eq!(run_colors(&mut session), Redraw::Needed, "the view moved");
        let second = kept(&session);
        assert!(second > before, "the second job passed more page starts");
        press(&mut session, 'o');
        press_code(&mut session, KeyCode::Esc);
        let after = kept(&session);
        assert!(after >= 1, "the states in front of the edit stay");
        assert!(after < second, "the states behind the edit go");
        assert_eq!(
            run_colors(&mut session),
            Redraw::Needed,
            "the edit asks again"
        );
    }

    #[test]
    fn a_late_first_analysis_takes_the_line_colors_until_it_arrives() {
        let (_directory, mut session) = opened("main.rs", "fn main() {}\n// note\n");
        let analysis = session
            .take_analysis_request()
            .expect("a whole file parses");
        assert!(
            session.take_line_color_job().is_none(),
            "the analysis is not late yet"
        );
        assert_eq!(session.next_deadline(), Some(WAIT_NOTICE_DELAY));
        session.advance_clock(WAIT_NOTICE_DELAY);
        assert_eq!(run_colors(&mut session), Redraw::Needed);
        assert!(highlights(&session) > 0, "the line engine colors the view");
        assert_eq!(session.next_deadline(), None);

        let result = analysis.run(&CancellationToken::new());
        assert_eq!(session.apply_analysis_result(result), Redraw::Needed);
        let entry = &session.analysis.buffers[&session.active()];
        assert!(entry.lines.spans().is_empty(), "Tree-sitter replaced them");
        assert!(highlights(&session) > 0);
        assert!(session.take_line_color_job().is_none());
    }

    #[test]
    fn a_whole_file_above_the_threshold_takes_the_line_colors() {
        let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
        assert_eq!(run_analysis(&mut session), Redraw::Needed);
        session.env.settings.files.large_file_bytes = 4;
        assert!(session.take_analysis_request().is_none());
        assert_eq!(run_colors(&mut session), Redraw::Needed);
        let entry = &session.analysis.buffers[&session.active()];
        assert!(entry.syntax.analysis().is_none(), "the tree is dropped");
        assert!(highlights(&session) > 0);
    }

    #[test]
    fn the_setting_turns_off_the_colors_of_a_large_file() {
        let (_directory, mut session) = open_large_rust(&rust_lines(100));
        session.env.settings.files.large_file_colors = false;
        assert!(session.take_line_color_job().is_none());
    }
}
