//! Loads text into a buffer, applies one edit transaction, and undoes it.
//!
//! This is the whole text-model workflow of `kvim-core`: a caller hands text
//! and a byte limit to [`TextBuffer::from_text`], describes a change as an
//! [`EditTransaction`], and reads the text and the cursor that one undo restores.
//! The crate does no input or output, so the example only asserts and prints
//! the resulting text.
//!
//! Run it with `cargo run -p kvim-core --example edit_with_undo`.

use std::error::Error;

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextBuffer, TextChange};

fn main() -> Result<(), Box<dyn Error>> {
    let mut buffer = TextBuffer::from_text("let x = 1;\n", BufferBytesMax::default())?;

    // Replace the character at column 8 with `42`. The positions are validated
    // character positions, not byte offsets.
    let start = buffer.char_position(8)?;
    let end = buffer.char_position(9)?;
    let range = CharRange::new(start, end)?;
    buffer.apply(EditTransaction::single(
        start,
        TextChange::replace(range, "42"),
    ))?;
    assert_eq!(buffer.to_string(), "let x = 42;\n");
    println!("edited: {}", buffer.to_string().trim_end());

    // One undo reverses the whole transaction and returns the cursor.
    assert_eq!(buffer.undo(), Some(start));
    assert_eq!(buffer.to_string(), "let x = 1;\n");
    println!("undone: {}", buffer.to_string().trim_end());

    // One redo applies it again.
    assert!(buffer.redo().is_some());
    assert_eq!(buffer.to_string(), "let x = 42;\n");
    Ok(())
}
