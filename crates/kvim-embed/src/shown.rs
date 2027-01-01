//! The part of one line that the memory editor reads.
//!
//! A short line reads completely, so a tab aligns from the line start. A long
//! line reads only the wanted columns, and a tab aligns from the first of
//! them. The cost of a row then does not depend on the length of its line.
//! See `docs/large-files.md`.

use std::ops::Range;

use kvim_core::{LONG_LINE_CHARS, LineIndex, TextBuffer};

use crate::Held;

/// The text of one line from the source column `origin` on.
pub(crate) struct ShownLine {
    /// The read characters, without the terminator.
    pub(crate) text: String,
    /// The source column of the first character of `text`.
    pub(crate) origin: usize,
}

impl ShownLine {
    /// Reads `line`. Of a line above [`LONG_LINE_CHARS`] it reads `columns`.
    pub(crate) fn read(buffer: &TextBuffer, line: LineIndex, columns: Range<usize>) -> Self {
        let len = buffer.line_len_chars(line).held();
        if len <= LONG_LINE_CHARS {
            return Self {
                text: buffer.line_text(line).held(),
                origin: 0,
            };
        }
        let origin = columns.start.min(len);
        Self {
            text: buffer.line_part(line, origin..columns.end).held(),
            origin,
        }
    }

    /// Returns the place of one source column in the read text.
    pub(crate) const fn column(&self, column: usize) -> usize {
        column.saturating_sub(self.origin)
    }
}
