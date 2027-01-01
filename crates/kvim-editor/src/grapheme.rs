//! The grapheme cluster rule of every cursor column.
//!
//! `core` validates character boundaries alone, because a cluster boundary needs
//! a segmentation table that `core` does not hold. This module holds that table
//! for the editor charter, so every cursor column stands on a cluster boundary
//! of its line. A combining mark therefore never parts from its letter, and one
//! step and one delete both take the whole cluster. See `docs/text-model.md`.
//!
//! Every function reads one line, and an ASCII line needs no segmentation at
//! all. Of a long line it reads only the characters around the column, so a
//! step costs the same on a line of any length (`docs/large-files.md`).

use std::ops::Range;

use kvim_core::{LONG_LINE_CHARS, LineIndex, TextBuffer, TextRead};
use unicode_segmentation::UnicodeSegmentation;

/// Returns the largest cluster boundary at or before `column`.
///
/// A column that already stands on a boundary stays unchanged. A column inside a
/// cluster moves back to the start of that cluster, because the cluster is one
/// unit for the reader.
pub(super) fn snapped_column(
    buffer: &TextBuffer,
    line: LineIndex,
    column: usize,
) -> TextRead<usize> {
    if column == 0 {
        return Ok(column);
    }
    let start = column.saturating_sub(CLUSTER_CHARS);
    let Some((text, origin)) = segment(buffer, line, start..column + CLUSTER_CHARS)? else {
        return Ok(column);
    };
    let column = column - origin;
    Ok(origin + boundary_at(&text, cluster_index(&text, column)))
}

/// Returns the smallest cluster boundary at or after `column`.
///
/// The result stops at the end of the line.
pub(super) fn boundary_at_or_after(
    buffer: &TextBuffer,
    line: LineIndex,
    column: usize,
) -> TextRead<usize> {
    let column = column.min(buffer.line_len_chars(line)?);
    let start = snapped_column(buffer, line, column)?;
    Ok(if start == column {
        column
    } else {
        column_right(buffer, line, start, 1)?
    })
}

/// The characters of one cluster that the scan of a long line expects at most.
///
/// Anchor: the Stream-Safe Text Format of Unicode (UAX #15) allows 30 marks
/// after a base character, so a cluster of a base and its marks holds 31.
const CLUSTER_CHARS: usize = 32;

/// Returns the text that a cluster walk over `columns` of one line segments,
/// with the column of its first character, or `None` for ASCII text.
///
/// A short line gives its complete text, so its clusters start at the line
/// start. A long line gives the characters of `columns` alone.
fn segment(
    buffer: &TextBuffer,
    line: LineIndex,
    columns: Range<usize>,
) -> TextRead<Option<(String, usize)>> {
    if buffer.line_len_chars(line)? <= LONG_LINE_CHARS {
        if buffer.line_is_ascii(line)? {
            return Ok(None);
        }
        return Ok(Some((buffer.line_text(line)?, 0)));
    }
    let text = buffer.line_part(line, columns.clone())?;
    Ok((!text.is_ascii()).then_some((text, columns.start)))
}

/// Returns the clusters of one line in order.
pub(super) fn clusters(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true)
}

/// Returns, for each character of a line, the first character of its cluster.
///
/// A word rule classifies these characters, so a combining mark takes the class
/// of its letter and never ends a word.
pub(super) fn cluster_bases(text: &str) -> Vec<char> {
    text.graphemes(true)
        .flat_map(|cluster| {
            let base = cluster.chars().next();
            cluster.chars().filter_map(move |_| base)
        })
        .collect()
}

/// Returns the column `count` clusters before `column`.
///
/// The walk stops at the first column of the line.
pub(super) fn column_left(
    buffer: &TextBuffer,
    line: LineIndex,
    column: usize,
    count: usize,
) -> TextRead<usize> {
    let reach = count.saturating_add(1).saturating_mul(CLUSTER_CHARS);
    let start = column.saturating_sub(reach);
    let Some((text, origin)) = segment(buffer, line, start..column + CLUSTER_CHARS)? else {
        return Ok(column.saturating_sub(count));
    };
    let index = cluster_index(&text, column - origin);
    Ok(origin + boundary_at(&text, index.saturating_sub(count)))
}

/// Returns the column `count` clusters after `column`.
///
/// The result can pass the end of the line, exactly as a character step can.
/// The caller clamps it against the line and the mode, so Normal mode still
/// stops on the last cluster.
pub(super) fn column_right(
    buffer: &TextBuffer,
    line: LineIndex,
    column: usize,
    count: usize,
) -> TextRead<usize> {
    let reach = count.saturating_add(1).saturating_mul(CLUSTER_CHARS);
    let start = column.saturating_sub(CLUSTER_CHARS);
    let Some((text, origin)) = segment(buffer, line, start..column.saturating_add(reach))? else {
        return Ok(column.saturating_add(count));
    };
    let index = cluster_index(&text, column - origin);
    Ok(origin + boundary_at(&text, index.saturating_add(count)))
}

/// Returns the number of complete clusters before `column`.
///
/// A column inside a cluster reports the clusters before that cluster, so the
/// index names the cluster that holds the column.
fn cluster_index(text: &str, column: usize) -> usize {
    let mut chars = 0;
    for (index, cluster) in text.graphemes(true).enumerate() {
        let next = chars + cluster.chars().count();
        if column < next {
            return index;
        }
        chars = next;
    }
    text.graphemes(true).count()
}

/// Returns the column where the cluster of `index` starts.
///
/// An index past the last cluster reports the end of the line, which is the
/// boundary that Insert mode stands on after the last character.
fn boundary_at(text: &str, index: usize) -> usize {
    let mut chars = 0;
    for (position, cluster) in text.graphemes(true).enumerate() {
        if position == index {
            return chars;
        }
        chars += cluster.chars().count();
    }
    chars
}

#[cfg(test)]
#[path = "grapheme_tests.rs"]
mod tests;
