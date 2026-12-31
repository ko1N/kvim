//! Tests of the search scan: the lines that one move reads, and the matches
//! that a move reaches.

use super::*;

use kvim_core::BufferBytesMax;
use kvim_settings::CaseSensitivity;

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, BufferBytesMax::default()).expect("the test text is small")
}

fn query(text: &str) -> SearchQuery {
    SearchQuery::new(text, SearchDirection::Forward).expect("the test query holds one short line")
}

/// Returns the position of one line and column.
fn at(buffer: &TextBuffer, line: usize, column: usize) -> CharPosition {
    let line = buffer.line_index(line).expect("the line exists");
    let column = buffer
        .source_column(line, column)
        .unwrap()
        .expect("the column exists");
    buffer.column_to_char(line, column).unwrap()
}

/// 2,000 lines with 5 matches each: 10,000 matches, above the 4,096 that the
/// removed match list held (TXT-13).
fn many_matches() -> TextBuffer {
    buffer(&"foo foo foo foo foo\n".repeat(2_000))
}

#[test]
fn a_move_reaches_a_match_behind_the_first_4096() {
    let text = many_matches();
    let settings = SearchSettings::default();
    let query = query("foo");
    let from = at(&text, 1_500, 0);

    let next = query.find(&text, from, SearchDirection::Forward, &settings);
    assert_eq!(next.unwrap(), Some(at(&text, 1_500, 4)));
    let previous = query.find(&text, from, SearchDirection::Backward, &settings);
    assert_eq!(previous.unwrap(), Some(at(&text, 1_499, 16)));

    // The last match wraps to the first, and the first to the last.
    let last = at(&text, 1_999, 16);
    assert_eq!(
        query
            .find(&text, last, SearchDirection::Forward, &settings)
            .unwrap(),
        Some(at(&text, 0, 0))
    );
    assert_eq!(
        query
            .find(&text, at(&text, 0, 0), SearchDirection::Backward, &settings)
            .unwrap(),
        Some(last)
    );
    assert_eq!(query.matches(&text, &settings).unwrap().len(), 10_000);
}

#[test]
fn a_move_reads_only_the_lines_up_to_its_match() {
    let mut source = "plain line\n".repeat(1_000);
    source.push_str("needle\n");
    source.push_str(&"plain line\n".repeat(1_000));
    source.push_str("needle\n");
    let text = buffer(&source);
    let settings = SearchSettings::default();
    let query = query("needle");

    // The match is 10 lines below the start, so the move reads 11 lines.
    let mut scan = Scan::new(&query, &text, &settings);
    let found = scan.step(at(&text, 990, 0), SearchDirection::Forward);
    assert_eq!(found.unwrap(), Some(at(&text, 1_000, 0)));
    assert_eq!(scan.lines_read, 11);

    let mut scan = Scan::new(&query, &text, &settings);
    let found = scan.step(at(&text, 1_005, 3), SearchDirection::Backward);
    assert_eq!(found.unwrap(), Some(at(&text, 1_000, 0)));
    assert_eq!(scan.lines_read, 6);

    // A query without a match reads each line one time, and the first line
    // one time more for the part in front of the start.
    let missing = SearchQuery::new("absent", SearchDirection::Forward).expect("a short query");
    let mut scan = Scan::new(&missing, &text, &settings);
    assert_eq!(
        scan.step(at(&text, 990, 0), SearchDirection::Forward)
            .unwrap(),
        None
    );
    assert_eq!(scan.lines_read, text.line_count() + 1);
}

#[test]
fn a_large_count_reads_the_text_at_most_three_times() {
    let mut source = String::new();
    for _ in 0..3 {
        source.push_str(&"plain line\n".repeat(500));
        source.push_str("needle\n");
    }
    let text = buffer(&source);
    let settings = SearchSettings::default();
    let query = query("needle");
    let from = at(&text, 0, 0);
    let matches = [at(&text, 500, 0), at(&text, 1_001, 0), at(&text, 1_502, 0)];

    for repeat in 1..=10 {
        let mut scan = Scan::new(&query, &text, &settings);
        let found = scan
            .step_nth(from, SearchDirection::Forward, repeat)
            .unwrap();
        assert_eq!(found, Some(matches[(repeat - 1) % 3]), "{repeat}n");
        assert!(scan.lines_read <= 3 * (text.line_count() + 1), "{repeat}n");

        let mut scan = Scan::new(&query, &text, &settings);
        let found = scan
            .step_nth(from, SearchDirection::Backward, repeat)
            .unwrap();
        assert_eq!(found, Some(matches[2 - (repeat - 1) % 3]), "{repeat}N");
    }

    // 999,999,999 = 3 * 333,333,333, so the move ends on the third match.
    let mut scan = Scan::new(&query, &text, &settings);
    let found = scan
        .step_nth(from, SearchDirection::Forward, 999_999_999)
        .unwrap();
    assert_eq!(found, Some(matches[2]));
    assert!(scan.lines_read <= 3 * (text.line_count() + 1));
}

#[test]
fn a_count_on_the_only_match_stays_on_it() {
    let text = buffer("one\nneedle\n");
    let settings = SearchSettings::default();
    let only = at(&text, 1, 0);
    for repeat in [1, 2, 7] {
        for direction in [SearchDirection::Forward, SearchDirection::Backward] {
            let found = query("needle")
                .find_nth(&text, only, direction, repeat, &settings)
                .unwrap();
            assert_eq!(found, Some(only));
        }
    }
    assert_eq!(
        query("absent")
            .find_nth(&text, only, SearchDirection::Forward, 3, &settings)
            .unwrap(),
        None
    );
}

#[test]
fn the_three_comparisons_agree_on_the_columns() {
    let settings = |case_sensitivity| SearchSettings {
        case_sensitivity,
        ..SearchSettings::default()
    };
    let columns = |text: &TextBuffer, query: &SearchQuery, settings: &SearchSettings| {
        let line = text.line_index(0).expect("the first line exists");
        query
            .line_matches(text, line, settings)
            .unwrap()
            .into_iter()
            .map(SourceColumn::get)
            .collect::<Vec<_>>()
    };
    // Matches overlap, in each comparison.
    let ascii = buffer("aAaa b\n");
    assert_eq!(
        columns(&ascii, &query("aa"), &settings(CaseSensitivity::Sensitive)),
        [2]
    );
    assert_eq!(
        columns(
            &ascii,
            &query("aa"),
            &settings(CaseSensitivity::Insensitive)
        ),
        [0, 1, 2]
    );
    // A character of several bytes in front of a match is one column.
    let wide = buffer("ää ÄÄä x\n");
    assert_eq!(
        columns(&wide, &query("ää"), &settings(CaseSensitivity::Sensitive)),
        [0]
    );
    assert_eq!(
        columns(&wide, &query("ää"), &settings(CaseSensitivity::Insensitive)),
        [0, 3, 4]
    );
    assert_eq!(
        columns(&wide, &query("x"), &settings(CaseSensitivity::Insensitive)),
        [7]
    );
    // A query longer than the line finds nothing.
    assert!(
        columns(
            &buffer("ab\n"),
            &query("abc"),
            &settings(CaseSensitivity::Insensitive)
        )
        .is_empty()
    );
}
