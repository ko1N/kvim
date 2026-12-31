//! Tests for the loaded buffers.

use kvim_core::{BufferBytesMax, merge_three_way};

use super::*;

fn text(content: &str) -> TextBuffer {
    TextBuffer::from_text(content, BufferBytesMax::default()).expect("the test text is small")
}

#[test]
fn an_open_conflict_moves_past_the_lines_that_a_merge_adds_in_front_of_it() {
    // The open conflict holds the lines 2 and 3 of the buffer.
    let base = text("a\nb\nc\nd\ne\n");
    let buffer = text("a\nb\nC\nD\ne\n");
    let file = text("0\n1\na\nb\nc\nd\n");
    let merge = merge_three_way(&base, &buffer, &file);
    assert!(merge.conflicts().is_empty());

    assert_eq!(shifted(LineSpan::new(2, 4), &merge), LineSpan::new(4, 6));
    // A span at the insertion point moves behind the added lines.
    assert_eq!(shifted(LineSpan::new(0, 0), &merge), LineSpan::new(2, 2));
}
