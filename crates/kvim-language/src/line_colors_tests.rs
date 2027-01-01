//! Tests for the engine rule and the line-engine jobs.
#![expect(
    clippy::single_range_in_vec_init,
    reason = "a view of one window is one line range"
)]

use super::*;

fn whole() -> ColorFacts {
    ColorFacts {
        large: false,
        bytes: 100,
        threshold: 1_000,
        analysis: false,
        late: false,
        line_syntax: true,
        large_file_colors: true,
    }
}

#[test]
fn the_rule_takes_tree_sitter_below_the_threshold() {
    let facts = whole();
    assert!(facts.parses_tree());
    assert_eq!(facts.engine(), ColorEngine::Tree);
    let present = ColorFacts {
        analysis: true,
        late: true,
        ..facts
    };
    assert_eq!(present.engine(), ColorEngine::Tree);
}

#[test]
fn the_rule_takes_the_line_engine_for_a_late_first_analysis() {
    let late = ColorFacts {
        late: true,
        ..whole()
    };
    assert_eq!(late.engine(), ColorEngine::Lines);
    assert!(
        late.parses_tree(),
        "the analysis still runs and replaces them"
    );
    let no_syntax = ColorFacts {
        line_syntax: false,
        ..late
    };
    assert_eq!(no_syntax.engine(), ColorEngine::Tree);
}

#[test]
fn the_rule_takes_the_line_engine_above_the_threshold() {
    let large = ColorFacts {
        large: true,
        bytes: 10_000,
        ..whole()
    };
    assert!(!large.parses_tree());
    assert_eq!(large.engine(), ColorEngine::Lines);
    let off = ColorFacts {
        large_file_colors: false,
        ..large
    };
    assert_eq!(off.engine(), ColorEngine::Plain);
    let grown = ColorFacts {
        bytes: 10_000,
        ..whole()
    };
    assert!(!grown.parses_tree());
    assert_eq!(grown.engine(), ColorEngine::Lines);
    let plain = ColorFacts {
        line_syntax: false,
        ..large
    };
    assert_eq!(plain.engine(), ColorEngine::Plain);
}

#[test]
fn an_edit_keeps_the_states_in_front_of_its_first_line() {
    let mut states = LineStates::default();
    states.edited(3);
    assert!(states.is_empty());
    assert_eq!(states.len(), 0);
}

#[cfg(feature = "engine-syntect")]
mod engine {
    use kvim_core::{LineEnding, MemoryPages, PagedText, TextBuffer};
    use kvim_syntax::{NeverCancelled, SyntaxRole};

    use super::*;

    /// Lines of about 100 bytes, so a page holds about 650 of them.
    fn long_text(lines: usize) -> String {
        let mut text = String::new();
        for line in 0..lines {
            text.push_str(&format!(
                "let value_{line:06} = {line}; // {}\n",
                "x".repeat(60)
            ));
        }
        text
    }

    fn large(text: &str) -> TextBuffer {
        let pages = MemoryPages::new(text.as_bytes());
        let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
        paged.finish_load();
        TextBuffer::paged(paged)
    }

    use std::sync::Arc;

    #[test]
    fn a_job_keeps_a_state_at_each_page_start_that_it_passes() {
        let text = TextBuffer::from_text(&long_text(3_000));
        let request = LineColorRequest::new("Rust", &LineStates::default(), [1_000..1_050]);
        let mut colors = request
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        let states = colors.take_states();
        // The view starts in the second page, so the job parses from the start.
        let kept: Vec<usize> = states.lines().collect();
        assert!(!kept.is_empty());
        for line in &kept {
            assert_ne!(page_of(&text, *line), page_of(&text, line - 1));
        }
        let pages = page_of(&text, 1_099).expect("the line exists");
        assert_eq!(kept.len(), pages, "one state for each page start passed");
        assert!(colors.covers(&[950..1_100]));
        assert!(
            colors
                .spans()
                .iter()
                .all(|span| (950..1_100).contains(&(span.line as usize)))
        );
        assert!(
            colors
                .spans()
                .windows(2)
                .all(|pair| pair[0].line <= pair[1].line)
        );
    }

    #[test]
    fn a_jump_into_the_middle_starts_one_screen_above_the_view() {
        let source = format!("/*\n{}", long_text(20_000));
        let text = large(&source);
        let shown = 15_000..15_040;
        let request = LineColorRequest::new("Rust", &LineStates::default(), [shown.clone()]);
        let mut colors = request
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        // The comment that the first line opens is not seen: the fresh state
        // colors code, which is the documented limit.
        let first = colors.spans().first().expect("the lines hold code").line;
        assert_eq!(first as usize, shown.start - 40);
        assert!(
            colors
                .spans()
                .iter()
                .any(|span| span.role == SyntaxRole::Keyword)
        );
        assert!(
            colors.take_states().len() <= 1,
            "the job passed one page start at most"
        );
    }

    #[test]
    fn a_near_state_continues_the_parse_of_a_comment() {
        let source = format!("/*\n{}", long_text(3_000));
        let text = TextBuffer::from_text(&source);
        let all_comment = |colors: &LineColors| {
            !colors.spans().is_empty()
                && colors
                    .spans()
                    .iter()
                    .all(|span| span.role == SyntaxRole::Comment)
        };
        let view = 1_700..1_740;
        let fresh = LineColorRequest::new("Rust", &LineStates::default(), [view.clone()])
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        assert!(
            !all_comment(&fresh),
            "without a state the view is too far from the start"
        );
        let mut states = LineStates::default();
        let mut first = LineColorRequest::new("Rust", &states, [700..760])
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        states.merge(first.take_states());
        assert_eq!(states.len(), 1, "the first job passed one page start");
        let second = LineColorRequest::new("Rust", &states, [view])
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        assert!(
            all_comment(&second),
            "the parse starts at the kept state inside the comment"
        );
    }

    #[test]
    fn states_of_another_syntax_are_not_used() {
        let text = TextBuffer::from_text(&long_text(3_000));
        let mut states = LineStates::default();
        let mut json = LineColorRequest::new("JSON", &states, [0..3_000])
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        states.merge(json.take_states());
        assert!(!states.is_empty());
        let mut rust = LineColorRequest::new("Rust", &states, [2_500..2_900])
            .run(&text, &NeverCancelled)
            .expect("nothing cancels");
        states.merge(rust.take_states());
        assert_eq!(states.len(), 2, "the job passed two page starts");
        assert!(
            states.lines().all(|line| line > 2_000),
            "the Rust states replaced the others"
        );
        states.edited(2_500);
        assert_eq!(states.len(), 1);
        assert!(states.lines().all(|line| line <= 2_500));
    }

    #[test]
    fn a_cancelled_job_returns_the_typed_failure() {
        let text = TextBuffer::from_text("fn one() {}\n");
        let request = LineColorRequest::new("Rust", &LineStates::default(), [0..1]);
        let cancelled = || true;
        assert_eq!(
            request.run(&text, &cancelled).err(),
            Some(HighlightFailure::Cancelled)
        );
    }

    #[test]
    fn each_line_syntax_exists_in_the_bundled_set() {
        let syntaxes = kvim_syntax::LineSyntaxes::load();
        for (_, name) in LINE_SYNTAXES {
            assert!(syntaxes.syntax(name).is_some(), "{name} is bundled");
        }
    }
}
