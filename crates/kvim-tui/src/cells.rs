//! Terminal-cell measurement for one buffer line.
//!
//! Rendering measures cells, never bytes and never characters. A wide character
//! occupies two cells. A tab expands to the next tab stop. `core` defines the
//! terminal-cell column, and this module is the boundary that measures it. See
//! `docs/text-model.md`.
//!
//! Line wrapping stays disabled, so one buffer line produces one terminal row.
//! A long line scrolls horizontally and clips at the window edge.

use std::borrow::Cow;
use std::ops::Range;

use unicode_width::UnicodeWidthChar;

use kvim_core::TerminalColumn;
use kvim_ui::LineInput;

/// The glyph that marks a text whose start does not fit the available cells.
pub(super) const TRUNCATION_MARKER: &str = "<";

/// The largest number of source characters that one rendered row reads.
///
/// One terminal row shows far fewer characters than this bound. The bound keeps
/// the horizontal scan finite for a single line that holds a whole file, and it
/// clips such a line deterministically.
pub(super) const ROW_SCAN_CHARS_MAX: usize = 64 * 1024;

/// The text that one rendered cell shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowSymbol {
    /// One source character starts in this cell.
    Char(char),
    /// The cell continues the wide character that started in the cell before it.
    WideTail,
    /// The cell shows one blank: tab padding, a clipped wide character, a
    /// control character, or space beyond the end of the line.
    Blank,
}

impl RowSymbol {
    /// Returns the text that the terminal writes into the cell.
    ///
    /// The continuation of a wide character writes an empty text, which is how
    /// a terminal cell buffer records the second half of that character.
    pub(super) fn as_str(self, scratch: &mut String) -> &str {
        match self {
            Self::Char(value) => {
                scratch.clear();
                scratch.push(value);
                scratch.as_str()
            }
            Self::WideTail => "",
            Self::Blank => " ",
        }
    }
}

/// One rendered cell of one buffer line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RowCell {
    /// The text that the cell shows.
    pub(super) symbol: RowSymbol,
    /// The source column that owns the cell.
    ///
    /// Every cell of one tab expansion and both cells of one wide character
    /// carry the same source column, so a selection or a match styles them
    /// together. A cell beyond the end of the line carries the next column, so
    /// a rectangular selection and the Insert cursor still find a cell.
    pub(super) column: usize,
}

/// Returns the cells that one character occupies, and the text it shows.
///
/// A tab reaches the next tab stop from `cell`. A combining mark occupies no
/// cell and joins the character before it. A control character occupies one
/// blank cell, because writing it would move the terminal cursor.
fn measure(value: char, cell: usize, tab_width: usize) -> (usize, Option<char>) {
    debug_assert!(tab_width >= 1, "the settings hold a non-zero tab width");
    if value == '\t' {
        return (tab_width - cell % tab_width, None);
    }
    // A line or paragraph separator is text of its line, and writing it could
    // break the terminal row.
    if matches!(value, '\u{2028}' | '\u{2029}') {
        return (1, None);
    }
    match value.width() {
        None => (1, None),
        Some(0) => (0, None),
        Some(width) => (width, Some(value)),
    }
}

/// Returns the number of cells that one character occupies outside a line.
///
/// The rule matches [`measure`] for every character except the tab, because a
/// tab reaches a tab stop that only a rendered buffer line defines.
fn char_cells(value: char) -> usize {
    if matches!(value, '\u{2028}' | '\u{2029}') {
        return 1;
    }
    value.width().unwrap_or(1)
}

/// Returns the number of terminal cells that one text occupies.
///
/// The measurement never counts bytes and never counts characters: a wide
/// character occupies two cells, a combining mark occupies none, and a control
/// character occupies one blank cell. The text carries no tab, because a tab
/// stop belongs to one rendered buffer line.
pub(super) fn text_cells(text: &str) -> usize {
    text.chars().take(ROW_SCAN_CHARS_MAX).map(char_cells).sum()
}

/// Shortens one text on the left so that it occupies at most `cells` cells.
///
/// The end of the text always survives, because the file name at the end of a
/// path names the buffer. A shortened text starts with [`TRUNCATION_MARKER`],
/// so a reader sees that the start is missing. The cut never splits a wide
/// character, so the result never overflows the available cells.
pub(super) fn truncate_cells_left(text: &str, cells: usize) -> Cow<'_, str> {
    if text_cells(text) <= cells {
        return Cow::Borrowed(text);
    }
    let Some(budget) = cells.checked_sub(text_cells(TRUNCATION_MARKER)) else {
        // A band without room for the marker shows nothing of the text.
        return Cow::Borrowed("");
    };
    let mut used = 0;
    let mut start = text.len();
    for (index, value) in text.char_indices().rev().take(ROW_SCAN_CHARS_MAX) {
        let width = char_cells(value);
        if used + width > budget {
            break;
        }
        used += width;
        start = index;
    }
    debug_assert!(used <= budget, "the loop stops before the budget overflows");
    Cow::Owned(format!("{TRUNCATION_MARKER}{}", &text[start..]))
}

/// Shortens one text on the right so that it occupies at most `cells` cells.
///
/// The start of the text always survives, because a code line reads from its
/// start. The cut counts cells, so it never splits a wide character.
pub(super) fn clip_cells(text: &str, cells: usize) -> &str {
    let mut used = 0;
    for (index, value) in text.char_indices() {
        let width = char_cells(value);
        if used + width > cells {
            return &text[..index];
        }
        used += width;
    }
    text
}

/// Breaks one text into the byte ranges of rows of at most `cells` cells each.
///
/// The break prefers the last space that fits, so a word survives one row
/// whenever it can. A word that is wider than the whole row breaks inside
/// itself, because no later break would ever fit it. The cut counts cells, so
/// it never splits a wide character. An empty text produces one empty range, so
/// a blank separator row survives.
///
/// Each range starts and ends at a character boundary, so a caller that holds
/// styled ranges over the same text keeps them across a break. One character
/// that is wider than a complete row takes one range of its own, and the
/// renderer then clips it. [`wrap_cells`] drops such a character instead,
/// because it answers text and a text row must fit its cells.
///
/// The scan reads at most [`ROW_SCAN_CHARS_MAX`] characters, so one
/// pathological text produces a finite number of rows.
pub(super) fn wrap_ranges(text: &str, cells: usize) -> Vec<Range<usize>> {
    debug_assert!(cells >= 1, "the caller reserves at least one cell for text");
    let mut rows: Vec<Range<usize>> = Vec::new();
    let mut start = 0;
    let mut used = 0;
    let mut scanned = 0;
    // The byte offset that follows the last space of the row, or `None` while
    // the row holds no space that a break may use.
    let mut after_space: Option<usize> = None;

    for (index, value) in text.char_indices().take(ROW_SCAN_CHARS_MAX) {
        let width = char_cells(value);
        if used + width > cells && index > start {
            // A break at the last space keeps the word whole, but only while it
            // leaves visible text behind. Leading indentation holds no word, so
            // the row breaks inside the word instead of emitting a blank row.
            let (end, next) =
                match after_space.filter(|at| !text[start..*at].trim_end_matches(' ').is_empty()) {
                    Some(at) => {
                        let mut end = at;
                        while text[start..end].ends_with(' ') {
                            end -= 1;
                        }
                        (end, at)
                    }
                    None => (index, index),
                };
            rows.push(start..end);
            start = next;
            used = text_cells(&text[start..index]);
            after_space = None;
        }
        used += width;
        scanned = index + value.len_utf8();
        if value == ' ' {
            after_space = Some(scanned);
        }
    }
    rows.push(start..scanned);

    debug_assert!(
        rows.iter()
            .all(|row| text.is_char_boundary(row.start) && text.is_char_boundary(row.end)),
        "every break stands between two characters, so a caller may slice the text"
    );
    rows
}

/// Breaks one text into rows of at most `cells` terminal cells each.
///
/// The rows follow [`wrap_ranges`], and no row overflows the available cells: a
/// character that is wider than a complete row fits no row at all, so this wrap
/// drops it.
pub(super) fn wrap_cells(text: &str, cells: usize) -> Vec<String> {
    let scan = text.chars().take(ROW_SCAN_CHARS_MAX);
    let kept: Cow<'_, str> = if scan.clone().any(|value| char_cells(value) > cells) {
        Cow::Owned(scan.filter(|value| char_cells(*value) <= cells).collect())
    } else {
        Cow::Borrowed(text)
    };

    let rows: Vec<String> = wrap_ranges(&kept, cells)
        .into_iter()
        .map(|row| kept[row].to_owned())
        .collect();
    debug_assert!(
        rows.iter().all(|row| text_cells(row) <= cells),
        "every break stops before the row overflows the available cells"
    );
    rows
}

/// Returns the rows that show the complete text in `width` cells and at most
/// `height` rows.
///
/// Rows break between words. A text that needs more rows that way fills each
/// row completely, as Neovim does. A control character shows in caret notation.
pub(super) fn fit_rows(text: &str, width: u16, height: usize) -> Option<Vec<String>> {
    let text = LineInput::shown(text);
    let cells = usize::from(width);
    // `wrap_cells` drops a character that is wider than a row.
    let complete = text.chars().all(|value| char_cells(value) <= cells);
    if !complete {
        return None;
    }
    let words = wrap_cells(&text, cells);
    if words.len() <= height {
        return Some(words);
    }
    let (rows, rest) = filled_rows(&text, cells, height);
    rest.is_empty().then_some(rows)
}

/// Fills at most `height` rows of `cells` cells with the start of `text`, and
/// returns them with the text that they do not hold.
///
/// A row ends where the next character does not fit, so no row breaks at a
/// word. A character that is wider than a complete row fits no row, so the
/// rows end before it.
pub(super) fn filled_rows(text: &str, cells: usize, height: usize) -> (Vec<String>, &str) {
    let mut rows: Vec<String> = Vec::new();
    let mut used = cells;
    for (index, value) in text.char_indices() {
        let width = char_cells(value);
        if width > cells {
            return (rows, &text[index..]);
        }
        if used + width > cells {
            if rows.len() == height {
                return (rows, &text[index..]);
            }
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(value);
        }
        used += width;
    }
    (rows, "")
}

/// Returns the terminal column of one source column inside one line.
///
/// The scan stops after [`ROW_SCAN_CHARS_MAX`] characters, so the result of a
/// pathological line stays finite and deterministic.
pub(super) fn terminal_column(text: &str, tab_width: usize, column: usize) -> TerminalColumn {
    let mut cell = 0;
    for (index, value) in text.chars().take(ROW_SCAN_CHARS_MAX).enumerate() {
        if index >= column {
            break;
        }
        cell += measure(value, cell, tab_width).0;
    }
    TerminalColumn::from_measured_cells(cell)
}

/// Lays out one buffer line into exactly `width` terminal cells.
///
/// `first_cell` is the terminal column of the first visible cell, so the caller
/// scrolls horizontally by moving that value. A character that the left edge or
/// the right edge splits renders as a blank, so clipping never writes half of a
/// wide character.
pub(super) fn layout_row(
    text: &str,
    tab_width: usize,
    first_cell: TerminalColumn,
    width: usize,
) -> Vec<RowCell> {
    let first_cell = first_cell.get();
    let end = first_cell.saturating_add(width);
    let mut cells: Vec<RowCell> = Vec::with_capacity(width);
    let mut cell = 0;
    let mut column = 0;

    for value in text.chars().take(ROW_SCAN_CHARS_MAX) {
        if cell >= end {
            break;
        }
        let (used, visible) = measure(value, cell, tab_width);
        if used == 0 {
            // A combining mark joins the character before it and owns no cell.
            column += 1;
            continue;
        }
        let complete = cell >= first_cell && cell + used <= end;
        for step in 0..used {
            let at = cell + step;
            if at < first_cell || at >= end {
                continue;
            }
            let symbol = match (step, visible) {
                (0, Some(value)) if complete => RowSymbol::Char(value),
                (_, Some(_)) if complete => RowSymbol::WideTail,
                _ => RowSymbol::Blank,
            };
            cells.push(RowCell { symbol, column });
        }
        cell += used;
        column += 1;
    }

    while cells.len() < width {
        cells.push(RowCell {
            symbol: RowSymbol::Blank,
            column,
        });
        column += 1;
    }
    debug_assert_eq!(
        cells.len(),
        width,
        "the layout produces one cell for every window column"
    );
    cells
}

#[cfg(test)]
#[path = "cells_tests.rs"]
mod tests;
