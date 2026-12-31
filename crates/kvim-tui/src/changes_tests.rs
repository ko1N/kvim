//! Tests for the incoming changes of a buffer.

use std::sync::Arc;

use kvim_core::BufferBytesMax;

use super::*;

const BUFFER: BufferId = BufferId::new(1);
const FIRST: BufferGeneration = BufferGeneration::from_number(0);
const SECOND: BufferGeneration = BufferGeneration::from_number(1);

fn hunk(old: (usize, usize), new: (usize, usize)) -> LineHunk {
    LineHunk {
        old: LineSpan::new(old.0, old.1),
        new: LineSpan::new(new.0, new.1),
    }
}

/// Returns a previous text of ten numbered lines without a source.
fn old() -> PreviousText {
    let text: String = (0..10).map(|line| format!("old {line}\n")).collect();
    let text = TextBuffer::from_text(&text, BufferBytesMax::default()).expect("the text is small");
    PreviousText::new(Arc::new(text), None)
}

/// Returns conflicts with the buffer spans and the file lines `0..1`.
fn conflicts(spans: &[(usize, usize)]) -> Vec<MergeConflict> {
    spans
        .iter()
        .map(|&(start, end)| MergeConflict {
            base: LineSpan::new(0, 1),
            buffer: LineSpan::new(start, end),
            file: LineSpan::new(0, 1),
        })
        .collect()
}

fn splice(first: usize, removed: usize, inserted: usize) -> LineSplice {
    LineSplice {
        first,
        removed,
        inserted,
    }
}

/// Returns the runs of the buffer as `(first, end, kind)`.
fn runs(changes: &IncomingChanges) -> Vec<(usize, usize, ChangeKind)> {
    changes
        .ranges(BUFFER, FIRST)
        .iter()
        .map(|range| (range.first(), range.end(), range.kind()))
        .collect()
}

fn recorded(hunks: &[LineHunk], line_count: usize) -> IncomingChanges {
    let mut changes = IncomingChanges::default();
    changes.record(BUFFER, FIRST, hunks, line_count, &old());
    changes
}

use ChangeKind::{Conflict, Incoming};

#[test]
fn each_hunk_marks_its_new_lines_and_a_deletion_marks_the_line_after_it() {
    let changes = recorded(
        &[
            hunk((1, 2), (1, 3)),
            hunk((4, 4), (5, 6)),
            hunk((8, 10), (9, 9)),
        ],
        12,
    );
    assert_eq!(
        runs(&changes),
        [(1, 3, Incoming), (5, 6, Incoming), (9, 10, Incoming)]
    );

    // A deletion at the end of the text marks the last line, and an empty
    // text marks nothing.
    assert_eq!(
        runs(&recorded(&[hunk((3, 5), (3, 3))], 3)),
        [(2, 3, Incoming)]
    );
    assert!(runs(&recorded(&[hunk((0, 2), (0, 0))], 0)).is_empty());
}

#[test]
fn a_second_change_of_the_same_lines_joins_the_first_range() {
    let mut changes = recorded(&[hunk((2, 4), (2, 4))], 10);
    changes.record(BUFFER, FIRST, &[hunk((3, 6), (3, 6))], 10, &old());
    changes.record(BUFFER, FIRST, &[hunk((6, 7), (6, 7))], 10, &old());
    assert_eq!(runs(&changes), [(2, 7, Incoming)]);
}

#[test]
fn an_edit_moves_the_ranges_and_a_removed_range_ends() {
    let mut changes = recorded(&[hunk((2, 4), (2, 4)), hunk((8, 9), (8, 9))], 12);
    // Two lines arrive above both ranges.
    changes.follow_edit(BUFFER, FIRST, &[splice(0, 0, 2)]);
    assert_eq!(runs(&changes), [(4, 6, Incoming), (10, 11, Incoming)]);
    // A line arrives inside the first range, which grows.
    changes.follow_edit(BUFFER, FIRST, &[splice(5, 0, 1)]);
    assert_eq!(runs(&changes), [(4, 7, Incoming), (11, 12, Incoming)]);
    // A line arrives right behind a range, which keeps its size.
    changes.follow_edit(BUFFER, FIRST, &[splice(7, 0, 1)]);
    assert_eq!(runs(&changes), [(4, 7, Incoming), (12, 13, Incoming)]);
    // The deletion of the front of a range keeps the rest of it.
    changes.follow_edit(BUFFER, FIRST, &[splice(3, 2, 0)]);
    assert_eq!(runs(&changes), [(3, 5, Incoming), (10, 11, Incoming)]);
    // The deletion of all lines of a range ends it.
    changes.follow_edit(BUFFER, FIRST, &[splice(9, 3, 0)]);
    assert_eq!(runs(&changes), [(3, 5, Incoming)]);
    // A replacement of the tail keeps the front alone.
    changes.follow_edit(BUFFER, FIRST, &[splice(4, 2, 3)]);
    assert_eq!(runs(&changes), [(3, 4, Incoming)]);
    changes.follow_edit(BUFFER, FIRST, &[splice(3, 1, 0)]);
    assert!(runs(&changes).is_empty());
}

#[test]
fn the_splices_of_one_change_apply_in_order() {
    let mut changes = recorded(&[hunk((5, 6), (5, 6))], 10);
    // The second splice names lines as the first one left them.
    changes.follow_edit(BUFFER, FIRST, &[splice(0, 1, 0), splice(4, 0, 2)]);
    assert_eq!(runs(&changes), [(6, 7, Incoming)]);
}

#[test]
fn moved_ranges_that_touch_join() {
    let mut changes = recorded(&[hunk((1, 2), (1, 2)), hunk((3, 4), (3, 4))], 6);
    changes.follow_edit(BUFFER, FIRST, &[splice(2, 1, 0)]);
    assert_eq!(runs(&changes), [(1, 3, Incoming)]);
}

#[test]
fn a_cursor_on_a_range_ends_it_and_a_conflict_stays_until_a_save() {
    let mut changes = recorded(&[hunk((1, 3), (1, 3))], 10);
    changes.record_conflicts(BUFFER, FIRST, &conflicts(&[(5, 7), (8, 8)]), 10, &old());
    assert!(!changes.mark_seen(BUFFER, FIRST, 0));
    assert!(!changes.mark_seen(BUFFER, FIRST, 5), "a conflict stays");
    assert!(changes.mark_seen(BUFFER, FIRST, 2));
    // A conflict without lines of the buffer marks the line after it.
    assert_eq!(runs(&changes), [(5, 7, Conflict), (8, 9, Conflict)]);
    changes.end_conflicts(BUFFER);
    assert!(runs(&changes).is_empty());
}

#[test]
fn an_overlap_with_a_conflict_joins_as_a_conflict_and_a_touch_does_not() {
    let mut changes = recorded(&[hunk((1, 3), (1, 3)), hunk((6, 7), (6, 7))], 10);
    changes.record_conflicts(BUFFER, FIRST, &conflicts(&[(2, 4), (7, 8)]), 10, &old());
    assert_eq!(
        runs(&changes),
        [(1, 4, Conflict), (6, 7, Incoming), (7, 8, Conflict)]
    );
}

#[test]
fn a_new_generation_ends_every_range() {
    let mut changes = recorded(&[hunk((1, 3), (1, 3))], 10);
    assert!(changes.ranges(BUFFER, SECOND).is_empty());
    assert!(!changes.mark_seen(BUFFER, SECOND, 1));
    changes.follow_edit(BUFFER, SECOND, &[]);
    assert!(runs(&changes).is_empty());

    let mut changes = recorded(&[hunk((1, 3), (1, 3))], 10);
    changes.record(BUFFER, SECOND, &[hunk((5, 6), (5, 6))], 10, &old());
    let ranges = changes.ranges(BUFFER, SECOND);
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].first(), 5);
}

#[test]
fn the_kind_of_a_line_reads_the_ascending_ranges() {
    let mut changes = recorded(&[hunk((1, 3), (1, 3))], 10);
    changes.record_conflicts(BUFFER, FIRST, &conflicts(&[(5, 6)]), 10, &old());
    let ranges = changes.ranges(BUFFER, FIRST);
    let kinds: Vec<_> = (0..7).map(|line| kind_of(ranges, line)).collect();
    assert_eq!(
        kinds,
        [
            None,
            Some(Incoming),
            Some(Incoming),
            None,
            None,
            Some(Conflict),
            None
        ]
    );
    changes.forget(BUFFER);
    assert!(runs(&changes).is_empty());
}

#[test]
fn a_range_keeps_the_previous_lines_in_line_order_and_its_source() {
    let mut changes = IncomingChanges::default();
    let labelled = PreviousText {
        source: Some(Arc::from("agent")),
        ..old()
    };
    changes.record(BUFFER, FIRST, &[hunk((1, 3), (1, 2))], 10, &labelled);
    changes.record(BUFFER, FIRST, &[hunk((5, 6), (2, 3))], 10, &old());
    let ranges = changes.ranges(BUFFER, FIRST);
    assert_eq!(ranges.len(), 1, "the touching ranges join");
    assert_eq!(
        ranges[0].previous_lines(9).unwrap(),
        ["old 1", "old 2", "old 5"]
    );
    assert_eq!(ranges[0].previous_lines(2).unwrap(), ["old 1", "old 2"]);
    assert_eq!(ranges[0].sources(), ["agent"]);

    // An added run replaced no line.
    let added = recorded(&[hunk((4, 4), (4, 6))], 10);
    assert!(
        added.ranges(BUFFER, FIRST)[0]
            .previous_lines(9)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_second_change_inside_a_range_keeps_the_text_before_the_first() {
    let mut changes = recorded(&[hunk((2, 5), (2, 5))], 10);
    changes.record(BUFFER, FIRST, &[hunk((3, 4), (3, 4))], 10, &old());
    let ranges = changes.ranges(BUFFER, FIRST);
    assert_eq!(
        ranges[0].previous_lines(9).unwrap(),
        ["old 2", "old 3", "old 4"]
    );
}

#[test]
fn a_seen_range_keeps_its_previous_lines_until_its_lines_change_again() {
    let mut changes = recorded(&[hunk((1, 2), (1, 2)), hunk((5, 6), (5, 6))], 10);
    changes.record_conflicts(BUFFER, FIRST, &conflicts(&[(8, 9)]), 10, &old());
    assert!(changes.mark_seen(BUFFER, FIRST, 1));
    assert_eq!(runs(&changes), [(5, 6, Incoming), (8, 9, Conflict)]);
    let seen = changes.at(BUFFER, FIRST, 1).expect("the seen range stays");
    assert_eq!(seen.previous_lines(9).unwrap(), ["old 1"]);
    assert!(changes.at(BUFFER, FIRST, 0).is_none());
    assert!(changes.at(BUFFER, SECOND, 1).is_none());

    // An edit moves the seen range as well.
    changes.follow_edit(BUFFER, FIRST, &[splice(0, 0, 1)]);
    assert!(changes.at(BUFFER, FIRST, 2).is_some());

    // `Space gx` ends every incoming range, and the conflict stays.
    assert!(changes.mark_all_seen(BUFFER, FIRST));
    assert!(!changes.mark_all_seen(BUFFER, FIRST));
    assert_eq!(runs(&changes), [(9, 10, Conflict)]);
    assert!(changes.at(BUFFER, FIRST, 6).is_some());

    // A new change of the lines of a seen range ends it.
    changes.record(BUFFER, FIRST, &[hunk((2, 3), (2, 3))], 11, &old());
    let range = changes.at(BUFFER, FIRST, 2).expect("the new range");
    assert_eq!(range.kind(), Incoming);
    assert_eq!(range.previous_lines(9).unwrap(), ["old 2"]);
    assert_eq!(runs(&changes), [(2, 3, Incoming), (9, 10, Conflict)]);
}

#[test]
fn a_step_finds_the_next_or_the_previous_start_and_never_wraps() {
    let changes = [(1, 3), (5, 6), (8, 10)];
    assert_eq!(step(&changes, 0, true), Some(1));
    assert_eq!(step(&changes, 1, true), Some(5));
    assert_eq!(step(&changes, 8, true), None);
    assert_eq!(
        step(&changes, 9, false),
        Some(8),
        "a line inside steps to its start"
    );
    assert_eq!(step(&changes, 5, false), Some(1));
    assert_eq!(step(&changes, 1, false), None);
    assert_eq!(step(&[], 0, true), None);
}

/// Applies the transaction that replaces `span` of `text` with `lines`.
fn replaced(text: &str, span: (usize, usize), lines: &str) -> Option<String> {
    let mut buffer =
        TextBuffer::from_text(text, BufferBytesMax::default()).expect("the text is small");
    let cursor = buffer.char_position(0).expect("zero is inside every text");
    let transaction =
        replacing_lines(&buffer, cursor, LineSpan::new(span.0, span.1), lines).unwrap()?;
    buffer.apply(transaction).expect("the span fits the text");
    Some(buffer.file_content().unwrap())
}

#[test]
fn replacing_lines_replaces_inserts_and_deletes_whole_lines() {
    assert_eq!(
        replaced("a\nb\nc\n", (1, 2), "x\ny\n").as_deref(),
        Some("a\nx\ny\nc\n")
    );
    assert_eq!(
        replaced("a\nc\n", (1, 1), "b\n").as_deref(),
        Some("a\nb\nc\n")
    );
    assert_eq!(
        replaced("a\nb\n", (2, 2), "c\n").as_deref(),
        Some("a\nb\nc\n")
    );
    assert_eq!(replaced("a\nb\nc\n", (1, 3), "").as_deref(), Some("a\n"));
    assert_eq!(replaced("a\nb\n", (0, 2), "").as_deref(), Some(""));
    assert_eq!(
        replaced("a\r\nb\r\n", (1, 2), "x\n").as_deref(),
        Some("a\r\nx\r\n")
    );
    assert_eq!(replaced("a\n", (1, 1), ""), None, "nothing changes");
    assert_eq!(
        replaced("a\n", (0, 3), "x\n"),
        None,
        "the span leaves the text"
    );
}

#[test]
fn lines_text_keeps_each_line_ending() {
    let text =
        TextBuffer::from_text("a\r\nb\nc", BufferBytesMax::default()).expect("the text is small");
    assert_eq!(
        lines_text(&text, LineSpan::new(0, 2)).unwrap().as_deref(),
        Some("a\r\nb\n")
    );
    assert_eq!(
        lines_text(&text, LineSpan::new(1, 1)).unwrap().as_deref(),
        Some("")
    );
    assert_eq!(lines_text(&text, LineSpan::new(2, 4)).unwrap(), None);
}
