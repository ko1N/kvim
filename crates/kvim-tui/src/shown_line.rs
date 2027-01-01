//! The part of one buffer line that a row draws.
//!
//! A row reads a short line completely, so a tab aligns from the line start as
//! in Neovim. Of a long line it reads only the visible columns, and a tab
//! aligns from the first visible character. The cost of a row then does not
//! depend on the length of its line (`docs/large-files.md`).

use kvim_core::{LONG_LINE_CHARS, LineIndex, TextBuffer, TextRead};

use super::cells::{RowCell, layout_row, terminal_column};

/// The text of one line that a row lays out, from the source column `origin`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ShownLine {
    /// The characters from `origin` on, without the terminator.
    pub(super) text: String,
    /// The source column of the first character of `text`.
    pub(super) origin: usize,
    /// The number of characters of the complete line.
    pub(super) line_len: usize,
}

impl ShownLine {
    /// Reads the part of `line` that a row of `width` cells shows from the
    /// source column `left_column` on.
    ///
    /// Each visible character takes one cell at least, so a long line reads
    /// `width` characters. A combining mark takes none, so a row of many marks
    /// can end before the right edge.
    pub(super) fn read(
        buffer: &TextBuffer,
        line: LineIndex,
        left_column: usize,
        width: usize,
    ) -> TextRead<Self> {
        let line_len = buffer.line_len_chars(line)?;
        if line_len <= LONG_LINE_CHARS {
            return Ok(Self {
                text: buffer.line_text(line)?,
                origin: 0,
                line_len,
            });
        }
        let end = left_column.saturating_add(width);
        Ok(Self {
            text: buffer.line_part(line, left_column..end)?,
            origin: left_column,
            line_len,
        })
    }

    /// Reports whether the row reads a part of a long line.
    pub(super) const fn is_part(&self) -> bool {
        self.line_len > LONG_LINE_CHARS
    }

    /// Lays out the row of `width` cells from the source column `left_column`.
    ///
    /// Each cell names its source column in the complete line.
    pub(super) fn layout(
        &self,
        tab_width: usize,
        left_column: usize,
        width: usize,
    ) -> Vec<RowCell> {
        let skip = left_column.saturating_sub(self.origin);
        let first_cell = terminal_column(&self.text, tab_width, skip);
        let mut row = layout_row(&self.text, tab_width, first_cell, width);
        for cell in &mut row {
            cell.column += self.origin;
        }
        row
    }

    /// Returns the cell of `column` counted from the cell of `left_column`, or
    /// `None` when the column lies left of the row.
    ///
    /// A column of a long line behind the read part lies right of the row.
    pub(super) fn cell_of(
        &self,
        tab_width: usize,
        left_column: usize,
        column: usize,
    ) -> Option<usize> {
        let first = left_column.checked_sub(self.origin)?;
        let column = column.checked_sub(self.origin)?;
        if column < first {
            return None;
        }
        if self.is_part() && column > self.text.chars().count() {
            return Some(usize::MAX);
        }
        let first_cell = terminal_column(&self.text, tab_width, first).get();
        Some(terminal_column(&self.text, tab_width, column).get() - first_cell)
    }
}

#[cfg(test)]
#[path = "shown_line_tests.rs"]
mod tests;
