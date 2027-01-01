use kvim_editor::{SearchDirection, SearchQuery};

use super::*;
use crate::session::test_unit::{message_of, sinks};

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
