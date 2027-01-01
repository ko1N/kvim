//! Tests of the highlight walk over the lines that the windows show.
#![expect(
    clippy::single_range_in_vec_init,
    reason = "a list of one line range is the input of one window"
)]

use super::*;

#[test]
fn merged_ranges_ascend_and_never_touch() {
    assert_eq!(merged([8..9, 0..2, 3..3, 1..4, 4..6]), vec![0..6, 8..9]);
    assert!(merged(Vec::new()).is_empty());
}

#[cfg(feature = "grammar-rust")]
#[test]
fn a_walk_of_the_shown_lines_equals_those_lines_of_the_complete_walk() {
    use std::path::Path;

    use kvim_core::BufferRevision;

    use crate::LanguageRegistry;

    let registry = LanguageRegistry::first_release();
    let adapter = registry
        .adapter(Path::new("analysis.rs"))
        .expect("the test build bundles Rust");
    let source: Arc<str> = Arc::from(include_str!("analysis.rs"));
    let mut highlighter = SyntaxHighlighter::new();
    let cancellation = CancellationToken::new();
    let whole = adapter
        .analyze(
            &AnalysisInput::new(BufferRevision::default(), Arc::clone(&source)),
            &mut highlighter,
            &cancellation,
        )
        .expect("the source is valid Rust");
    assert!(whole.shown_lines().is_none());
    assert!(whole.covers(&[0..10_000]));

    let expect = |lines: &[Range<usize>]| -> Vec<HighlightSpan> {
        whole
            .highlights()
            .iter()
            .filter(|span| {
                lines
                    .iter()
                    .any(|range| range.contains(&(span.line as usize)))
            })
            .copied()
            .collect()
    };
    let windows = [40..60, 10..20, 55..70];
    let shown = adapter
        .analyze(
            &AnalysisInput::new(BufferRevision::default(), Arc::clone(&source))
                .showing(windows.clone()),
            &mut highlighter,
            &cancellation,
        )
        .expect("the source is valid Rust");
    assert_eq!(shown.shown_lines(), Some(&[10..20, 40..70][..]));
    assert!(shown.covers(&[12..14, 41..69]));
    assert!(!shown.covers(&[19..21]));
    assert_eq!(shown.highlights(), expect(&windows).as_slice());

    // A scroll walks the kept tree over the new lines.
    let later = [100..130];
    let scrolled = shown
        .showing(later.clone(), &mut highlighter, &cancellation)
        .expect("the walk reads the kept tree");
    assert_eq!(scrolled.revision(), shown.revision());
    assert_eq!(scrolled.highlights(), expect(&later).as_slice());

    // The walk asks the token, so a cancelled scroll stops.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        shown
            .showing([0..5], &mut highlighter, &cancelled)
            .err(),
        Some(AnalysisError::Cancelled)
    );
}
