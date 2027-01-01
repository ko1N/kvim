//! The rope side of one change: its line splices, the lone carriage returns
//! behind it, and the replay of a recorded transaction.

use ropey::{Rope, RopeSlice};

use super::buffer::LineSplice;
use super::coordinates::CharPosition;
use super::history::{AppliedTransaction, Replaced};

/// Returns the line splices of changes that `rope` already holds.
///
/// Each change names its start in `rope`, the old text, and the new text. The
/// changes ascend.
pub(super) fn line_splices<'a>(
    rope: &Rope,
    changes: impl Iterator<Item = (usize, &'a str, &'a str)>,
) -> Vec<LineSplice> {
    let breaks = |text: &str| RopeSlice::from(text).len_lines() - 1;
    let ends_a_line = |text: &str| text.is_empty() || text.ends_with('\n');
    changes
        .map(|(start, old, new)| {
            let line = rope.char_to_line(start);
            // A change of complete lines starts at its own line. Every other
            // change keeps the start of its first line, so it starts below it.
            let whole_lines =
                rope.line_to_char(line) == start && ends_a_line(old) && ends_a_line(new);
            LineSplice {
                first: line + usize::from(!whole_lines),
                removed: breaks(old),
                inserted: breaks(new),
            }
        })
        .filter(|splice| splice.removed > 0 || splice.inserted > 0)
        .collect()
}

/// Reports whether the text ends with a line ending.
pub(super) fn ends_with_line_ending(rope: &Rope) -> bool {
    let len_chars = rope.len_chars();
    len_chars > 0 && rope.char(len_chars - 1) == '\n'
}

/// Asserts that the rope ends lines where this module does.
///
/// The `ropey` line features are global to one build. A dependent that enables
/// `cr_lines` or `unicode_lines` would make the rope count other line ends, so
/// every line number and every edit would be wrong.
pub(super) fn assert_rope_line_ends() {
    assert_eq!(
        Rope::from_str("\r\u{b}\u{c}\u{85}\u{2028}\u{2029}").len_lines(),
        1,
        "kvim needs ropey without its `cr_lines` and `unicode_lines` features"
    );
}

/// Returns the position of each carriage return that no line feed follows.
///
/// The function reads the complete text, so only a load calls it.
pub(super) fn lone_carriage_returns_of(rope: &Rope) -> Vec<CharPosition> {
    let mut found = Vec::new();
    let mut chunk_start = 0;
    // A CRLF file holds one carriage return on each line. Thus the scan reads
    // the next byte from the chunk, not with one rope lookup for each one.
    let mut chunks = rope.chunks().peekable();
    while let Some(chunk) = chunks.next() {
        for (index, _) in chunk.match_indices('\r') {
            let next = chunk.as_bytes().get(index + 1).or_else(|| {
                chunks
                    .peek()
                    .and_then(|following| following.as_bytes().first())
            });
            if next != Some(&b'\n') {
                let at = chunk_start + index;
                found.push(CharPosition::from_validated(rope.byte_to_char(at)));
            }
        }
        chunk_start += chunk.len();
    }
    found
}

/// Returns the lone carriage returns of the text after one set of changes.
///
/// `before` holds the positions in the text before the changes, and `rope`
/// holds the text after them. The changes ascend. The function reads only the
/// replacement of each change and the one character in front of it, because a
/// change can give that character a different successor. It never reads the
/// rest of the text, so the cost of one edit follows the size of the edit.
pub(super) fn lone_carriage_returns_after(
    before: &[CharPosition],
    rope: &Rope,
    changes: impl Iterator<Item = Replaced>,
) -> Vec<CharPosition> {
    let mut after: Vec<CharPosition> = Vec::with_capacity(before.len());
    let mut kept = before.iter().map(|position| position.get()).peekable();
    // The distance between a position behind the last change and its position
    // in the text after the changes.
    let mut grown = 0_usize;
    let mut shrunk = 0_usize;
    for change in changes {
        // The character in front of the change keeps its position, but its
        // successor can differ, so the scan below decides it again.
        while let Some(position) = kept.next_if(|position| position + 1 < change.old_start) {
            after.push(CharPosition::from_validated(position + grown - shrunk));
        }
        while kept
            .next_if(|position| *position < change.old_start + change.old_chars)
            .is_some()
        {}
        let first = change.new_start.saturating_sub(1);
        let end = change.new_start + change.new_chars;
        let mut chars = rope.chars_at(first).peekable();
        for position in first..end {
            let Some(character) = chars.next() else {
                break;
            };
            let lone = character == '\r' && chars.peek() != Some(&'\n');
            // Two changes that touch share the character between them.
            if lone && after.last().is_none_or(|last| last.get() < position) {
                after.push(CharPosition::from_validated(position));
            }
        }
        grown = end;
        shrunk = change.old_start + change.old_chars;
    }
    after.extend(kept.map(|position| CharPosition::from_validated(position + grown - shrunk)));
    debug_assert!(
        after.windows(2).all(|pair| pair[0] < pair[1]),
        "the kept positions and the scanned ranges both ascend"
    );
    after
}

/// Applies one recorded transaction to the rope.
///
/// The changes run in descending order, so the position of every remaining
/// change stays valid while the rope changes.
pub(super) fn replay(rope: &mut Rope, entry: &AppliedTransaction) {
    for change in entry.changes.iter().rev() {
        rope.remove(change.start..change.start + change.removed_chars);
        rope.insert(change.start, &change.inserted);
    }
}
