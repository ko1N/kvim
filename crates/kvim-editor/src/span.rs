//! The characters that a range covers on one line.
//!
//! An operator, a Visual selection, and a paste name their ends as cursor
//! positions, and a cursor names a whole grapheme cluster or an empty line. This
//! module is the one owner of the step from such a position to a character
//! range, so no caller adds one character to an end. See `docs/text-model.md`.

use std::ops::Range;

use kvim_core::{CharPosition, CharRange, LineIndex, TextBuffer, TextRead};

use super::grapheme;

/// What an inclusive end takes where its line holds no character.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LineBreak {
    /// Nothing. A motion such as `$` never joins two lines through its end.
    Kept,
    /// The line break. A Visual selection shows that break as selected.
    Taken,
}

/// Returns the position after the text that an inclusive end at `at` covers.
///
/// On a character that text is the complete grapheme cluster. Behind the last
/// character of a line, which includes every empty line, `line_break` decides.
pub(super) fn inclusive_end(
    buffer: &TextBuffer,
    at: CharPosition,
    line_break: LineBreak,
) -> TextRead<CharPosition> {
    let line = buffer.char_to_line(at)?;
    let column = buffer.char_to_column(at)?.get();
    let start = buffer.line_start(line)?.get();
    let end = if column < buffer.line_len_chars(line)? {
        start + grapheme::boundary_at_or_after(buffer, line, column + 1)?
    } else {
        match line_break {
            LineBreak::Kept => content_end(buffer, line)?.get(),
            LineBreak::Taken => match buffer.line_index(line.get() + 1) {
                Ok(next) => buffer.line_start(next)?.get(),
                Err(_) => buffer.len_chars(),
            },
        }
    };
    Ok(buffer
        .char_position(end)
        .expect("a boundary of a buffer line stays inside the buffer"))
}

/// Returns the position behind the last character of one line.
pub(super) fn content_end(buffer: &TextBuffer, line: LineIndex) -> TextRead<CharPosition> {
    Ok(buffer
        .char_position(buffer.line_start(line)?.get() + buffer.line_len_chars(line)?)
        .expect("the content of a buffer line stays inside the buffer"))
}

/// Returns the part of a selected range that a change can remove or replace.
///
/// A buffer always ends with a line ending, so a selection that reaches behind
/// the last line stops in front of that ending.
pub(super) fn keeping_final_line_break(
    buffer: &TextBuffer,
    range: CharRange,
) -> TextRead<CharRange> {
    let last = buffer
        .line_index(buffer.line_count() - 1)
        .expect("a buffer holds at least one line");
    let end = range.end().min(content_end(buffer, last)?);
    Ok(CharRange::new(range.start().min(end), end).expect("the start does not follow the end"))
}

/// Returns the columns of the clusters that the columns `left..=right` touch.
///
/// A rectangle names character columns, and one column can fall inside a
/// cluster of another line. The result widens to whole clusters and stops at
/// the line end.
pub(super) fn covered_columns(
    buffer: &TextBuffer,
    line: LineIndex,
    left: usize,
    right: usize,
) -> TextRead<Range<usize>> {
    let left = left.min(buffer.line_len_chars(line)?);
    Ok(grapheme::snapped_column(buffer, line, left)?
        ..grapheme::boundary_at_or_after(buffer, line, right.saturating_add(1))?)
}
