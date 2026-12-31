use super::*;
use crate::difference::tests::{SplitMix, buffer};

fn span(start: usize, end: usize) -> LineSpan {
    LineSpan::new(start, end)
}

/// Merges and applies the outside part, and returns the merge and the text.
fn merged(base: &str, ours: &str, theirs: &str) -> (ThreeWayMerge, String) {
    let mut target = buffer(ours);
    let merge = merge_three_way(&buffer(base), &target, &buffer(theirs));
    if let Some(transaction) = merge.transaction() {
        target
            .apply(transaction.clone())
            .expect("the transaction fits the buffer");
    }
    (merge, target.file_content().unwrap())
}

#[test]
fn changes_on_different_lines_both_stay() {
    let (merge, text) = merged("a\nb\nc\nd\ne\n", "a\nB\nc\nd\ne\n", "a\nb\nc\nx\ny\nd\n");
    assert_eq!(text, "a\nB\nc\nx\ny\nd\n");
    assert!(merge.conflicts().is_empty());
    assert_eq!(
        merge.incoming(),
        [
            LineHunk {
                old: span(3, 3),
                new: span(3, 5)
            },
            LineHunk {
                old: span(4, 5),
                new: span(6, 6)
            },
        ]
    );
}

#[test]
fn neighbouring_lines_merge_without_a_conflict() {
    let (merge, text) = merged("a\nb\n", "A\nb\n", "a\nB\n");
    assert_eq!(text, "A\nB\n");
    assert!(merge.conflicts().is_empty());
}

#[test]
fn a_conflict_keeps_the_lines_of_the_buffer() {
    let (merge, text) = merged("a\nb\nc\n", "x\nB\nc\n", "y\nb\nc\nz\n");
    assert_eq!(text, "x\nB\nc\nz\n");
    assert_eq!(
        merge.conflicts(),
        [MergeConflict {
            base: span(0, 2),
            buffer: span(0, 2),
            file: span(0, 2)
        }]
    );
}

#[test]
fn two_insertions_at_one_place_conflict() {
    let (merge, text) = merged("a\n", "a\nx\n", "a\ny\n");
    assert_eq!(text, "a\nx\n");
    assert_eq!(
        merge.conflicts(),
        [MergeConflict {
            base: span(1, 1),
            buffer: span(1, 2),
            file: span(1, 2)
        }]
    );
}

#[test]
fn an_equal_change_on_both_sides_is_no_conflict() {
    let (merge, text) = merged("a\nb\n", "a\nc\n", "a\nc\n");
    assert_eq!(text, "a\nc\n");
    assert!(merge.conflicts().is_empty());
    assert!(merge.transaction().is_none());
}

#[test]
fn the_file_gives_new_line_endings_to_untouched_lines() {
    let (merge, text) = merged("a\nb\nc\n", "a\nB\nc\n", "a\r\nb\r\nc\r\n");
    assert_eq!(text, "a\r\nB\nc\r\n");
    assert!(merge.conflicts().is_empty());
}

#[test]
fn a_file_without_lines_empties_a_clean_region() {
    let (merge, text) = merged("a\n", "a\n", "");
    assert_eq!(text, "");
    assert_eq!(
        merge.incoming(),
        [LineHunk {
            old: span(0, 1),
            new: span(0, 0)
        }]
    );
    let (_, text) = merged("", "", "a\n");
    assert_eq!(text, "a\n");
}

#[test]
fn seeded_random_merges_keep_their_invariants() {
    let mut random = SplitMix(0x6d65_7267);
    for _ in 0..2_000 {
        let base = random.text(6);
        let ours = random.text(6);
        let theirs = random.text(6);

        // An unchanged buffer takes the whole file.
        let (merge, text) = merged(&base, &base, &theirs);
        assert!(merge.conflicts().is_empty(), "{base:?} {theirs:?}");
        assert_eq!(
            text,
            buffer(&theirs).file_content().unwrap(),
            "{base:?} {theirs:?}"
        );

        // An unchanged file changes nothing.
        let (merge, text) = merged(&base, &ours, &base);
        assert!(merge.transaction().is_none() && merge.conflicts().is_empty());
        assert_eq!(text, buffer(&ours).file_content().unwrap());

        // Each conflict holds the lines of the buffer and the file.
        let (merge, text) = merged(&base, &ours, &theirs);
        let result = buffer(&text);
        let result_lines = super::line_keys(&result);
        let buffer_text = buffer(&ours);
        let buffer_lines = super::line_keys(&buffer_text);
        let file_text = buffer(&theirs);
        let file_lines = super::line_keys(&file_text);
        let mut shift = 0_isize;
        let mut incoming = merge.incoming().iter().peekable();
        for conflict in merge.conflicts() {
            // An empty hunk at the place of an empty conflict can lie on
            // either side of it, so it waits for the next conflict.
            let start = conflict.buffer.start;
            while let Some(hunk) = incoming.next_if(|hunk| {
                hunk.new.end <= start && (hunk.new.start < start || !conflict.buffer.is_empty())
            }) {
                shift += signed(hunk.new.len()) - signed(hunk.old.len());
            }
            if conflict.buffer.is_empty() {
                continue;
            }
            let before = offset(conflict.buffer.start, -shift);
            assert_eq!(
                result_lines[conflict.buffer.start..conflict.buffer.end],
                buffer_lines[before..before + conflict.buffer.len()]
            );
            assert!(conflict.file.end <= file_lines.len());
        }
    }
}
