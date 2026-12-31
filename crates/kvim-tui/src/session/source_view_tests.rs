//! Tests for the source presentation and the source change emphasis of the session.

use ratatui::layout::Rect;

use kvim_input::{Command, Mode};
use kvim_path::WorktreeRelativePath;
use kvim_workspace::temp::TempDir;

use crate::buffer_view::{WINBAR_ROWS, gutter_cells};
use crate::source_change_emphasis::SourceChangeEmphasisRefusal;
use crate::source_presentation::{
    SOURCE_PRESENTATION_CONTEXT_ROWS, SourceAnnotation, SourcePresentation,
};

use super::*;
use crate::session::test_support::*;

#[test]
fn source_change_generation_uses_max_once_then_refuses_requests() {
    let directory = TempDir::new("source-change-generation-max");
    directory.write("current.rs", "current\n");
    directory.write("next.rs", "next\n");
    let mut session = file_session(&directory.path);
    session.set_source_change_generation_for_test(u64::MAX - 1);

    session
        .emphasize_source_change(source_change("current.rs"))
        .expect("the maximum identity remains available");
    let completion = session
        .take_file_request()
        .expect("the request is queued")
        .run();
    let _ = session.apply_file_result(completion);
    assert_eq!(session.take_source_change_result(), Some(Ok(())));
    assert!(session.source_change_emphasis().is_some());

    assert_eq!(
        session.emphasize_source_change(source_change("next.rs")),
        Err(SourceChangeEmphasisRefusal::Exhausted)
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn source_change_clear_at_exhaustion_removes_emphasis_and_keeps_requests_disabled() {
    let directory = TempDir::new("source-change-clear-exhausted");
    directory.write("current.rs", "current\n");
    let mut session = file_session(&directory.path);
    session.set_source_change_generation_for_test(u64::MAX - 1);
    session
        .emphasize_source_change(source_change("current.rs"))
        .expect("the maximum identity remains available");
    let completion = session
        .take_file_request()
        .expect("the request is queued")
        .run();
    let _ = session.apply_file_result(completion);
    assert!(session.source_change_emphasis().is_some());

    assert_eq!(session.clear_source_change_emphasis(), Redraw::Needed);
    assert!(session.source_change_emphasis().is_none());
    assert_eq!(
        session.emphasize_source_change(source_change("current.rs")),
        Err(SourceChangeEmphasisRefusal::Exhausted)
    );
}

#[test]
fn source_change_exhaustion_and_clear_make_queued_completions_obsolete() {
    for invalidation in ["replacement", "clear"] {
        let directory = TempDir::new(invalidation);
        directory.write("old.rs", "old\n");
        directory.write("new.rs", "new\n");
        let mut session = file_session(&directory.path);
        session.set_source_change_generation_for_test(u64::MAX - 1);
        session
            .emphasize_source_change(source_change("old.rs"))
            .expect("the maximum identity remains available");
        let completion = session
            .take_file_request()
            .expect("the old request is queued")
            .run();

        match invalidation {
            "replacement" => assert_eq!(
                session.emphasize_source_change(source_change("new.rs")),
                Err(SourceChangeEmphasisRefusal::Exhausted)
            ),
            "clear" => assert_eq!(session.clear_source_change_emphasis(), Redraw::Skipped),
            _ => unreachable!("the fixed test table contains both invalidations"),
        }
        let _ = session.apply_file_result(completion);
        assert_eq!(
            session.take_source_change_result(),
            Some(Err(SourceChangeEmphasisRefusal::Obsolete))
        );
        assert!(session.source_change_emphasis().is_none());
    }
}

#[test]
fn source_presentation_reserves_a_viewport_row_only_in_its_focused_split() {
    let (mut session, unfocused, focused) = source_presentation_split_session(20);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));

    let focused_height = session
        .windows()
        .viewport(focused)
        .expect("the focused split has a viewport")
        .height_rows()
        .get();
    let unfocused_height = session
        .windows()
        .viewport(unfocused)
        .expect("the unfocused split has a viewport")
        .height_rows()
        .get();
    assert_eq!(
        unfocused_height,
        focused_height + 1,
        "only the focused split reserves the presentation panel row"
    );
}

#[test]
fn source_presentation_navigation_keeps_a_range_that_fits_the_reduced_viewport_visible() {
    const LINES: usize = 40;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    // The panel row reduces the source rows, so the installed presentation
    // itself reports the height that the range must exactly fill.
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "probe".to_owned())],
    ));
    let window = session.windows().focused_window();
    let rows = usize::from(
        session
            .windows()
            .viewport(window)
            .expect("the focused window has a viewport")
            .height_rows()
            .get(),
    );
    let first = LINES / 2;
    let last = first + rows - 1;
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(0, 0, "first".to_owned()),
            SourceAnnotation::new(first, last, "second".to_owned()),
        ],
    ));

    session
        .next_source_annotation()
        .expect("the second annotation exists");

    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window has a viewport");
    assert_eq!(
        usize::from(viewport.height_rows().get()),
        rows,
        "the panel row keeps the reduced source height"
    );
    assert_eq!(session.cursor().line().get(), first);
    assert!(
        viewport.first_line() <= first,
        "the start of the range stays visible"
    );
    assert!(
        last < viewport.first_line() + rows,
        "the viewport must include the selected range endpoint"
    );
}

#[test]
fn source_presentation_navigation_keeps_context_above_a_range_taller_than_the_viewport() {
    const LINES: usize = 40;
    let first = LINES / 2;
    let last = LINES - 1;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(0, 0, "first".to_owned()),
            SourceAnnotation::new(first, last, "second".to_owned()),
        ],
    ));

    session
        .next_source_annotation()
        .expect("the second annotation exists");

    let window = session.windows().focused_window();
    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window has a viewport");
    let rows = usize::from(viewport.height_rows().get());
    assert!(
        last - first + 1 > rows,
        "the test range must be taller than the viewport"
    );
    assert_eq!(session.cursor().line().get(), first);
    assert_eq!(
        first - viewport.first_line(),
        SOURCE_PRESENTATION_CONTEXT_ROWS,
        "a range that no offset can fit keeps its context rows"
    );
}

#[test]
fn source_annotation_commands_dispatch_without_wrapping_and_place_the_viewport() {
    const LINES: usize = 20;
    let start = SOURCE_PRESENTATION_CONTEXT_ROWS - 1;
    let middle = LINES / 2;
    let end = LINES - 1;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(start, start, "start".to_owned()),
            SourceAnnotation::new(middle, middle, "middle".to_owned()),
            SourceAnnotation::new(end, end, "end".to_owned()),
        ],
    ));
    let _ = session.clear_message();
    let window = session.windows().focused_window();
    let rows = usize::from(
        session
            .windows()
            .viewport(window)
            .expect("the focused window has a viewport")
            .height_rows()
            .get(),
    );
    assert!(
        rows > SOURCE_PRESENTATION_CONTEXT_ROWS && rows < LINES - middle,
        "the test geometry must hold the context rows and still clamp at the file end"
    );

    assert_eq!(
        first_line(&session, window),
        0,
        "an annotation above the context rows shows the file start"
    );
    assert_eq!(session.cursor().line().get(), start);
    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Skipped,
        "the first annotation refuses a previous step"
    );
    assert_eq!(
        session
            .source_presentation()
            .expect("the presentation remains installed")
            .selected_index(),
        0
    );

    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        middle - first_line(&session, window),
        SOURCE_PRESENTATION_CONTEXT_ROWS
    );
    assert_eq!(session.cursor().line().get(), middle);

    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        first_line(&session, window),
        LINES - rows,
        "the file end clamps the reveal to the last full viewport"
    );
    assert!(
        end - first_line(&session, window) > SOURCE_PRESENTATION_CONTEXT_ROWS,
        "the clamp puts the annotation below the context rule"
    );
    assert_eq!(session.cursor().line().get(), end);
    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Skipped,
        "the last annotation refuses a next step"
    );
    assert_eq!(first_line(&session, window), LINES - rows);
    assert_eq!(session.cursor().line().get(), end);

    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        middle - first_line(&session, window),
        SOURCE_PRESENTATION_CONTEXT_ROWS
    );
    assert_eq!(session.cursor().line().get(), middle);
    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(first_line(&session, window), 0);
    assert_eq!(session.cursor().line().get(), start);
}

#[test]
fn source_presentation_panel_press_leaves_the_cursor_and_selection_unchanged() {
    let mut session = source_presentation_session(&["first", "second"]);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));
    let window = session.windows().focused_window();
    let area = session
        .windows()
        .layout()
        .area(window)
        .expect("the focused window is visible");
    let before_cursor = session.cursor();

    assert_eq!(
        session.handle_event(click(area.x, area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before_cursor);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());
}

#[test]
fn source_presentation_panel_drag_ends_without_selecting_a_hidden_row() {
    let mut session = source_presentation_session(&["first", "second"]);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));
    let window = session.windows().focused_window();
    let area = session
        .windows()
        .layout()
        .area(window)
        .expect("the focused window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let source_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, source_row), NOW);
    let before_cursor = session.cursor();

    assert_eq!(
        session.handle_event(drag(x, area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before_cursor);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());
}
