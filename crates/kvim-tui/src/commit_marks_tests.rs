use kvim_core::{BufferBytesMax, TextBuffer, line_difference};

use super::*;

/// Returns the marks of `new` against `old`.
fn marks(old: &str, new: &str) -> (LineMarks, usize) {
    let bound = BufferBytesMax::default();
    let old = TextBuffer::from_text(old, bound).expect("the text loads");
    let new = TextBuffer::from_text(new, bound).expect("the text loads");
    let difference = line_difference(&old, &new);
    let count = new.line_count();
    (LineMarks::from_hunks(difference.hunks(), count), count)
}

/// Returns the kind of every line.
fn kinds(old: &str, new: &str) -> Vec<Option<HunkKind>> {
    let (marks, count) = marks(old, new);
    (0..count).map(|line| marks.kind(line)).collect()
}

#[test]
fn each_kind_marks_its_own_lines() {
    assert_eq!(
        kinds("a\nb\nc\nd\n", "a\nB\nc\nnew\nd\n"),
        vec![
            None,
            Some(HunkKind::Changed),
            None,
            Some(HunkKind::Added),
            None
        ]
    );
}

#[test]
fn a_deletion_marks_the_line_after_it() {
    assert_eq!(
        kinds("a\nb\nc\n", "a\nc\n"),
        vec![None, Some(HunkKind::Deleted)]
    );
}

#[test]
fn a_deletion_at_the_end_marks_the_last_line() {
    assert_eq!(
        kinds("a\nb\nc\n", "a\nb\n"),
        vec![None, Some(HunkKind::Deleted)]
    );
    // An empty text still shows one line, which carries the mark.
    assert_eq!(kinds("a\n", ""), vec![Some(HunkKind::Deleted)]);
}

#[test]
fn equal_texts_mark_nothing_and_a_new_file_marks_every_line() {
    assert_eq!(kinds("a\nb\n", "a\nb\n"), vec![None, None]);
    assert_eq!(LineMarks::AllAdded.kind(7), Some(HunkKind::Added));
}

#[test]
fn the_runs_of_one_hunk_form_one_change_with_its_committed_lines() {
    let (marks, count) = marks("a\nb\nc\nd\n", "a\nB\nY\nc\nd\nE\n");
    assert_eq!(marks.changes(count), [(1, 3), (5, 6)]);
    assert_eq!(marks.committed_lines(2), Some(LineSpan::new(1, 2)));
    assert_eq!(marks.committed_lines(5), Some(LineSpan::new(4, 4)));
    assert_eq!(marks.committed_lines(0), None);

    assert_eq!(LineMarks::AllAdded.changes(3), [(0, 3)]);
    assert!(LineMarks::AllAdded.changes(0).is_empty());
    assert_eq!(
        LineMarks::AllAdded.committed_lines(1),
        Some(LineSpan::default())
    );
}
