//! Applies an outside change of a file to a clean and to a modified buffer.
//!
//! A clean buffer takes the line difference to the file as one undo step. A
//! buffer with unsaved lines merges the base text, its own lines, and the file,
//! and keeps its lines where both changed the same lines. The crate does no
//! input or output, so the file texts are fixed strings here.
//!
//! Run it with `cargo run -p kvim-core --example merge_outside_change`.

use std::error::Error;

use kvim_core::{BufferBytesMax, TextBuffer, line_difference, merge_three_way};

fn main() -> Result<(), Box<dyn Error>> {
    let limit = BufferBytesMax::default();

    // A clean buffer: the difference applies as one transaction.
    let mut buffer = TextBuffer::from_text("one\ntwo\nthree\n", limit)?;
    let file = TextBuffer::from_text("one\n2\nthree\nfour\n", limit)?;
    let difference = line_difference(&buffer, &file);
    for hunk in difference.hunks() {
        println!("hunk {:?}: {:?} -> {:?}", hunk.kind(), hunk.old, hunk.new);
    }
    if let Some(transaction) = difference.transaction() {
        buffer.apply(transaction.clone())?;
    }
    assert_eq!(buffer.file_content().unwrap(), file.file_content().unwrap());
    buffer.undo();
    assert_eq!(buffer.file_content().unwrap(), "one\ntwo\nthree\n");

    // A modified buffer: the outside part merges, and a conflict keeps the
    // lines of the user.
    let base = TextBuffer::from_text("a\nb\nc\nd\n", limit)?;
    let mut buffer = TextBuffer::from_text("A\nb\nc\nd\n", limit)?;
    let file = TextBuffer::from_text("x\nb\nc\nD\n", limit)?;
    let merge = merge_three_way(&base, &buffer, &file);
    if let Some(transaction) = merge.transaction() {
        buffer.apply(transaction.clone())?;
    }
    assert_eq!(buffer.file_content().unwrap(), "A\nb\nc\nD\n");
    for conflict in merge.conflicts() {
        println!(
            "conflict: buffer {:?}, file {:?}",
            conflict.buffer, conflict.file
        );
    }
    println!("merged: {:?}", buffer.file_content().unwrap());
    Ok(())
}
