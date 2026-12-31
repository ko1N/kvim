use std::sync::OnceLock;

use super::*;
use crate::{NeverCancelled, SyntaxRole};

/// One decoded set for every test, because a load takes a while.
fn syntaxes() -> &'static LineSyntaxes {
    static SYNTAXES: OnceLock<LineSyntaxes> = OnceLock::new();
    SYNTAXES.get_or_init(LineSyntaxes::load)
}

fn rust() -> LineSyntax<'static> {
    syntaxes().syntax("Rust").expect("the set holds Rust")
}

/// Returns the role of each span with its text.
fn roles<'l>(line: &'l str, spans: &[HighlightSpan]) -> Vec<(&'l str, SyntaxRole)> {
    spans
        .iter()
        .map(|span| {
            (
                &line[span.start_byte as usize..span.end_byte as usize],
                span.role,
            )
        })
        .collect()
}

#[test]
fn a_rust_line_returns_the_roles_of_its_ranges() {
    let line = "let count: u32 = 42; // note";
    let spans = rust().color_line(&mut rust().fresh_state(), 7, line);
    let found = roles(line, &spans);
    assert!(found.contains(&("let", SyntaxRole::Keyword)), "{found:?}");
    assert!(found.contains(&("u32", SyntaxRole::Type)), "{found:?}");
    assert!(found.contains(&("42", SyntaxRole::Number)), "{found:?}");
    assert!(
        found.contains(&("// note", SyntaxRole::Comment)),
        "{found:?}"
    );
    assert!(spans.iter().all(|span| span.line == 7));
    assert!(
        spans
            .windows(2)
            .all(|pair| pair[0].end_byte <= pair[1].start_byte)
    );
    assert!(
        spans
            .iter()
            .all(|span| span.end_byte as usize <= line.len())
    );
}

#[test]
fn a_string_includes_its_quotes() {
    let line = "let s = \"hi\";";
    let spans = rust().color_line(&mut rust().fresh_state(), 0, line);
    assert!(roles(line, &spans).contains(&("\"hi\"", SyntaxRole::String)));
}

#[test]
fn the_state_carries_a_comment_to_the_next_line() {
    let syntax = rust();
    let mut state = syntax.fresh_state();
    let _ = syntax.color_line(&mut state, 0, "/* open");
    assert_ne!(state, syntax.fresh_state());
    let kept = state.clone();
    let line = "still comment */ let";
    let spans = syntax.color_line(&mut state, 1, line);
    let found = roles(line, &spans);
    assert_eq!(found[0], ("still comment */", SyntaxRole::Comment));
    assert!(found.contains(&("let", SyntaxRole::Keyword)));
    // A kept state resumes to the same spans and the same next state.
    let mut resumed = kept;
    assert_eq!(syntax.color_line(&mut resumed, 1, line), spans);
    assert_eq!(resumed, state);
}

#[test]
fn a_line_break_is_no_part_of_a_span() {
    let syntax = rust();
    let plain = syntax.color_line(&mut syntax.fresh_state(), 0, "// note");
    assert_eq!(
        syntax.color_line(&mut syntax.fresh_state(), 0, "// note\n"),
        plain
    );
    assert_eq!(
        syntax.color_line(&mut syntax.fresh_state(), 0, "// note\r\n"),
        plain
    );
}

#[test]
fn a_line_above_the_bound_returns_no_span_and_a_fresh_state() {
    let syntax = rust();
    let mut state = syntax.fresh_state();
    let _ = syntax.color_line(&mut state, 0, "/* open");
    let long = format!("// {}", "x".repeat(LINE_CHARS_MAX));
    assert!(syntax.color_line(&mut state, 1, &long).is_empty());
    assert_eq!(state, syntax.fresh_state());
}

#[test]
fn a_line_at_the_bound_is_colored() {
    let syntax = rust();
    // Multibyte characters: the bound counts characters, not bytes.
    let line = format!("//{}", "é".repeat(LINE_CHARS_MAX - 2));
    assert_eq!(line.chars().count(), LINE_CHARS_MAX);
    let spans = syntax.color_line(&mut syntax.fresh_state(), 0, &line);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].end_byte as usize, line.len());
}

#[test]
fn color_lines_numbers_each_line_and_stops_on_cancellation() {
    let syntax = rust();
    let mut state = syntax.fresh_state();
    let spans = syntax
        .color_lines(&mut state, 10, ["fn a() {}", "fn b() {}"], &NeverCancelled)
        .expect("nothing cancels");
    assert!(spans.iter().any(|span| span.line == 10));
    assert!(spans.iter().any(|span| span.line == 11));

    let mut cancelled = syntax.fresh_state();
    let stop = || true;
    let result = syntax.color_lines(&mut cancelled, 0, ["/* open"], &stop);
    assert_eq!(result, Err(HighlightFailure::Cancelled));
    assert_eq!(cancelled, syntax.fresh_state());
}

#[test]
fn a_json_line_names_its_keys_and_literals() {
    let json = syntaxes().syntax("JSON").expect("the set holds JSON");
    let line = r#"{"key": true, "n": 1.5}"#;
    let spans = json.color_line(&mut json.fresh_state(), 0, line);
    let found = roles(line, &spans);
    assert!(found.contains(&("true", SyntaxRole::Boolean)), "{found:?}");
    assert!(found.contains(&("1.5", SyntaxRole::Number)), "{found:?}");
}

#[test]
fn a_syntax_is_found_by_its_exact_name() {
    assert!(syntaxes().syntax("rust").is_none());
    assert!(syntaxes().names().any(|name| name == "Rust"));
    assert_eq!(rust().name(), "Rust");
}

#[test]
#[should_panic(expected = "the state belongs to this syntax")]
fn a_state_of_another_syntax_is_refused() {
    let json = syntaxes().syntax("JSON").expect("the set holds JSON");
    let _ = rust().color_line(&mut json.fresh_state(), 0, "{}");
}
