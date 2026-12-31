use std::num::NonZeroU16;

use kvim_core::{BufferBytesMax, TextBuffer};
use kvim_editor::{EditingState, SearchDirection, SearchQuery, Viewport, WindowState};
use kvim_settings::EditorSettings;

use super::*;
use crate::session::test_unit::{message_of, sinks};

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(
        text,
        BufferBytesMax::new(EditorSettings::default().files.max_file_bytes)
            .expect("the default limit is valid"),
    )
    .expect("the test text loads")
}

fn window() -> WindowState {
    WindowState::new(Viewport::new(NonZeroU16::MIN, NonZeroU16::MIN))
}

fn query(text: &str) -> SearchQuery {
    SearchQuery::new(text, SearchDirection::Forward).expect("the test query is valid")
}

#[test]
fn a_text_that_is_no_query_reports_its_reason_and_returns_nothing() {
    let mut out = sinks();

    assert!(SearchState::parse("", &mut out).is_none());

    let message = message_of(&out).expect("the refusal is reported");
    assert_eq!(message.level(), MessageLevel::Error);
}

#[test]
fn a_valid_text_parses_without_a_report() {
    let mut out = sinks();

    assert!(SearchState::parse("alpha", &mut out).is_some());
    assert!(message_of(&out).is_none());
}

#[test]
fn a_run_moves_the_cursor_to_the_next_match_and_remembers_the_query() {
    let text = buffer("alpha\nbeta\nalpha\n");
    let mut state = SearchState::default();
    let mut editing = EditingState::new();
    let mut view = window();
    let mut out = sinks();

    let redraw = state.run(
        query("beta"),
        &mut editing,
        &text,
        &EditorSettings::default(),
        &mut view,
        &mut out,
    );

    assert_eq!(redraw, Redraw::Needed);
    assert_eq!(
        view.cursor().position(&text),
        text.line_start(text.line_index(1).expect("the second line exists"),)
    );
    assert!(state.active.is_some());
    assert!(message_of(&out).is_none());
}

#[test]
fn a_run_without_a_match_reports_it_keeps_the_cursor_and_remembers_the_query() {
    let text = buffer("alpha\n");
    let mut state = SearchState::default();
    let mut editing = EditingState::new();
    let mut view = window();
    let mut out = sinks();
    let before = view.cursor().position(&text);

    let _ = state.run(
        query("zeta"),
        &mut editing,
        &text,
        &EditorSettings::default(),
        &mut view,
        &mut out,
    );

    assert_eq!(view.cursor().position(&text), before);
    assert!(state.active.is_some());
    assert_eq!(
        message_of(&out).map(|message| message.text()),
        Some("no match")
    );
}

#[test]
fn ending_a_search_redraws_once() {
    let mut state = SearchState {
        active: Some(ActiveSearch {
            query: query("alpha"),
        }),
    };

    assert_eq!(state.end(), Redraw::Needed);
    assert!(state.active.is_none());
    assert_eq!(state.end(), Redraw::Skipped);
}
