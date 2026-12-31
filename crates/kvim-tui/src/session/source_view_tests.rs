//! Tests for the source view unit, built without a session.

use kvim_path::WorktreeRelativePath;

use super::*;
use crate::session::test_unit::sinks;
use crate::source_change_emphasis::SourceChangeRange;
use crate::source_presentation::SourceAnnotation;

fn path(text: &str) -> WorktreeRelativePath {
    WorktreeRelativePath::new(text).expect("the test path is relative")
}

fn presentation() -> SourcePresentation {
    SourcePresentation::new(
        path("shown.rs"),
        vec![
            SourceAnnotation::new(1, 2, "first".to_owned()),
            SourceAnnotation::new(4, 5, "second".to_owned()),
        ],
    )
}

#[test]
fn a_presentation_is_active_only_for_its_own_file() {
    let mut view = SourceView::new();
    let shown = path("shown.rs");
    assert!(!view.presentation_is_active(Some(&shown)));
    view.presentation = Some(presentation());
    assert!(view.presentation_is_active(Some(&shown)));
    assert!(!view.presentation_is_active(Some(&path("other.rs"))));
    assert!(!view.presentation_is_active(None));
}

#[test]
fn selection_refuses_without_a_presentation_or_for_another_file() {
    let mut view = SourceView::new();
    assert_eq!(
        view.select_next(false),
        Err(SourcePresentationRefusal::NoPresentation)
    );
    view.presentation = Some(presentation());
    assert_eq!(
        view.select_previous(false),
        Err(SourcePresentationRefusal::WrongFile)
    );
}

#[test]
fn selection_moves_between_annotations_and_reports_the_selected_lines() {
    let mut view = SourceView::new();
    assert_eq!(view.selected_lines(), None);
    view.presentation = Some(presentation());
    assert_eq!(view.selected_lines(), Some((1, 2)));
    view.select_next(true).expect("a second annotation exists");
    assert_eq!(view.selected_lines(), Some((4, 5)));
    assert_eq!(
        view.select_next(true),
        Err(SourcePresentationRefusal::AtLast)
    );
    view.select_previous(true)
        .expect("the first annotation exists");
    assert_eq!(view.selected_lines(), Some((1, 2)));
}

#[test]
fn clearing_the_presentation_asks_for_a_redraw_once() {
    let mut view = SourceView::new();
    let mut out = sinks();
    assert_eq!(view.clear_presentation(&mut out), Redraw::Skipped);
    view.presentation = Some(presentation());
    assert_eq!(view.clear_presentation(&mut out), Redraw::Needed);
    assert!(view.presentation.is_none());
}

#[test]
fn clearing_the_emphasis_invalidates_the_pending_generation() {
    let mut view = SourceView::new();
    let mut out = sinks();
    let generation = view.allocate_generation().expect("an identity is free");
    assert!(view.change_generation.is_current(generation));
    let first = view.install_emphasis(SourceChangeEmphasis::new(
        path("shown.rs"),
        vec![SourceChangeRange::new(3, 4)],
    ));
    assert_eq!(first, 3);
    assert_eq!(view.clear_emphasis(&mut out), Redraw::Needed);
    assert!(!view.change_generation.is_current(generation));
    assert_eq!(view.clear_emphasis(&mut out), Redraw::Skipped);
}

#[test]
fn a_taken_result_leaves_no_result() {
    let mut view = SourceView::new();
    view.change_result = Some(Ok(()));
    view.presentation_result = Some(Err(SourcePresentationRefusal::Busy));
    assert_eq!(view.take_change_result(), Some(Ok(())));
    assert_eq!(view.take_change_result(), None);
    assert_eq!(
        view.take_presentation_result(),
        Some(Err(SourcePresentationRefusal::Busy))
    );
    assert_eq!(view.take_presentation_result(), None);
}
