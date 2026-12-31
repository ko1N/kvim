//! The line difference of two texts and the transaction that applies it.
//!
//! The `similar` crate computes a Myers difference over the lines of two
//! buffers, which is the default algorithm of Git. Lines compare without their
//! line ending. The transaction still turns the old text into the new text, so
//! it also changes the ending of a line whose content stayed. See
//! `docs/changes.md`.
//!
//! The functions read no file and hold no clock. A worker calls them, never the
//! event loop. The example
//! [`merge_outside_change.rs`](../examples/merge_outside_change.rs) shows the
//! workflow.

use std::borrow::Cow;

use similar::{Algorithm, DiffOp, capture_diff_slices};

use super::buffer::BufferLines;
use crate::{CharPosition, CharRange, EditTransaction, TextBuffer, TextChange};

/// One range of whole lines, zero-based, with an exclusive end.
///
/// An empty span names the position in front of line `start`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct LineSpan {
    /// The first line of the span.
    pub start: usize,
    /// The line behind the last line of the span.
    pub end: usize,
}

impl LineSpan {
    /// Creates a span from its first line and its end.
    ///
    /// # Panics
    ///
    /// Panics when `end` lies before `start`.
    #[must_use]
    pub fn new(start: usize, end: usize) -> Self {
        assert!(start <= end, "a line span ascends");
        Self { start, end }
    }

    /// Returns the number of lines of the span.
    #[must_use]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    /// Reports whether the span holds no line.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }
}

/// What one hunk did to the old lines.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HunkKind {
    /// New lines in front of an old line, and no old line removed.
    Added,
    /// Old lines replaced by new lines.
    Changed,
    /// Old lines removed, and no new line added.
    Deleted,
}

/// One run of lines that differs between an old and a new text.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LineHunk {
    /// The lines of the old text.
    pub old: LineSpan,
    /// The lines of the new text that replace them.
    pub new: LineSpan,
}

impl LineHunk {
    /// Returns what the hunk did.
    #[must_use]
    pub const fn kind(self) -> HunkKind {
        match (self.old.is_empty(), self.new.is_empty()) {
            (true, _) => HunkKind::Added,
            (false, true) => HunkKind::Deleted,
            (false, false) => HunkKind::Changed,
        }
    }
}

/// The hunks between two texts and the transaction that applies them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineDifference {
    hunks: Vec<LineHunk>,
    transaction: Option<EditTransaction>,
}

impl LineDifference {
    /// Returns the hunks in ascending order.
    ///
    /// A line whose content stayed and whose ending changed is in no hunk.
    #[must_use]
    pub fn hunks(&self) -> &[LineHunk] {
        &self.hunks
    }

    /// Returns the transaction that turns the old text into the new text.
    ///
    /// It is `None` when both texts are equal.
    #[must_use]
    pub const fn transaction(&self) -> Option<&EditTransaction> {
        self.transaction.as_ref()
    }

    /// Returns the hunks and the transaction.
    #[must_use]
    pub fn into_parts(self) -> (Vec<LineHunk>, Option<EditTransaction>) {
        (self.hunks, self.transaction)
    }
}

/// Computes the line difference between `old` and `new`.
///
/// The transaction applies to `old` and turns its text into the text of `new`,
/// as [`TextBuffer::file_content`] shows it. Its cursor is the start of its
/// first change, and a caller can replace it with
/// [`EditTransaction::with_cursor_before`].
///
/// # Examples
///
/// ```
/// use kvim_core::{BufferBytesMax, HunkKind, TextBuffer, line_difference};
///
/// let limit = BufferBytesMax::default();
/// let mut buffer = TextBuffer::from_text("one\ntwo\nthree\n", limit).expect("small");
/// let file = TextBuffer::from_text("one\r\n2\r\nthree\r\nfour\r\n", limit).expect("small");
///
/// let difference = line_difference(&buffer, &file);
/// let kinds: Vec<_> = difference.hunks().iter().map(|hunk| hunk.kind()).collect();
/// assert_eq!(kinds, [HunkKind::Changed, HunkKind::Added]);
///
/// let transaction = difference.transaction().expect("the texts differ").clone();
/// buffer.apply(transaction).expect("the transaction fits the buffer");
/// assert_eq!(buffer.file_content().unwrap(), file.file_content().unwrap());
///
/// // The whole outside change is one undo step.
/// buffer.undo();
/// assert_eq!(buffer.file_content().unwrap(), "one\ntwo\nthree\n");
/// ```
#[must_use]
pub fn line_difference(old: &TextBuffer, new: &TextBuffer) -> LineDifference {
    let old_lines = line_keys(old);
    let new_lines = line_keys(new);
    let hunks = hunks_of(&old_lines, &new_lines);

    let mut changes = ChangeList::new(old);
    let mut old_line = 0;
    let mut new_line = 0;
    for hunk in &hunks {
        changes.fix_endings(new, old_line, new_line, hunk.old.start - old_line);
        changes.replace(hunk.old, new, hunk.new);
        old_line = hunk.old.end;
        new_line = hunk.new.end;
    }
    changes.fix_endings(new, old_line, new_line, old_lines.len() - old_line);
    let transaction = changes.finish(new_lines.len());
    LineDifference { hunks, transaction }
}

/// Returns the content of each line without its ending.
///
/// A buffer that holds no line has no key, although its rope holds one line
/// ending.
pub(super) fn line_keys(buffer: &TextBuffer) -> Vec<Cow<'_, str>> {
    if buffer.lines == BufferLines::NoLine {
        return Vec::new();
    }
    (0..buffer.line_count())
        .map(|line| {
            let slice = buffer.rope.line(line);
            let content = slice.slice(..slice.len_chars() - ending_of(buffer, line).len());
            content
                .as_str()
                .map_or_else(|| Cow::Owned(content.to_string()), Cow::Borrowed)
        })
        .collect()
}

/// Returns the hunks between two lists of lines, in ascending order.
pub(super) fn hunks_of(old: &[Cow<'_, str>], new: &[Cow<'_, str>]) -> Vec<LineHunk> {
    let mut hunks: Vec<LineHunk> = Vec::new();
    for operation in capture_diff_slices(Algorithm::Myers, old, new) {
        if let DiffOp::Equal { .. } = operation {
            continue;
        }
        let old_range = operation.old_range();
        let new_range = operation.new_range();
        match hunks.last_mut() {
            // A delete and an insert at the same place form one changed hunk.
            Some(last) if last.old.end == old_range.start && last.new.end == new_range.start => {
                last.old.end = old_range.end;
                last.new.end = new_range.end;
            }
            _ => hunks.push(LineHunk {
                old: LineSpan::new(old_range.start, old_range.end),
                new: LineSpan::new(new_range.start, new_range.end),
            }),
        }
    }
    hunks
}

/// Returns the ending of one line of a buffer that holds lines.
pub(super) fn ending_of(buffer: &TextBuffer, line: usize) -> &'static str {
    let slice = buffer.rope.line(line);
    let len = slice.len_chars();
    debug_assert!(
        len > 0 && slice.char(len - 1) == '\n',
        "every line of the rope carries its own terminator"
    );
    if len >= 2 && slice.char(len - 2) == '\r' {
        "\r\n"
    } else {
        "\n"
    }
}

/// The ascending changes of one transaction on a target buffer.
pub(super) struct ChangeList<'a> {
    target: &'a TextBuffer,
    changes: Vec<TextChange>,
}

impl<'a> ChangeList<'a> {
    pub(super) const fn new(target: &'a TextBuffer) -> Self {
        Self {
            target,
            changes: Vec::new(),
        }
    }

    /// Returns the buffer that the changes apply to.
    pub(super) const fn target(&self) -> &'a TextBuffer {
        self.target
    }

    /// Replaces the target lines `lines` with the lines `source_lines` of
    /// `source`, each with its own ending.
    pub(super) fn replace(&mut self, lines: LineSpan, source: &TextBuffer, source_lines: LineSpan) {
        let text: String = if source_lines.is_empty() {
            String::new()
        } else {
            source
                .rope
                .slice(
                    source.rope.line_to_char(source_lines.start)
                        ..source.rope.line_to_char(source_lines.end),
                )
                .into()
        };
        let rope = &self.target.rope;
        let range = if self.target.lines == BufferLines::NoLine {
            // The lone line ending of an empty buffer goes, because the new
            // lines carry their own.
            debug_assert!(lines.is_empty(), "an empty buffer holds no line");
            char_range(0, rope.len_chars())
        } else {
            char_range(rope.line_to_char(lines.start), rope.line_to_char(lines.end))
        };
        self.changes.push(TextChange::replace(range, text));
    }

    /// Gives `count` target lines from `line` the endings of the source lines
    /// from `source_line`. Their content is equal.
    pub(super) fn fix_endings(
        &mut self,
        source: &TextBuffer,
        line: usize,
        source_line: usize,
        count: usize,
    ) {
        for offset in 0..count {
            self.fix_ending(source, line + offset, source_line + offset);
        }
    }

    /// Gives one target line the ending of one source line.
    pub(super) fn fix_ending(&mut self, source: &TextBuffer, line: usize, source_line: usize) {
        let old = ending_of(self.target, line);
        let new = ending_of(source, source_line);
        if old != new {
            let end = self.target.rope.line_to_char(line + 1);
            self.changes
                .push(TextChange::replace(char_range(end - old.len(), end), new));
        }
    }

    /// Returns the transaction, or `None` without a change.
    ///
    /// `result_lines` is the line count after the changes. A result without a
    /// line removes every line, and the buffer keeps its last line ending.
    pub(super) fn finish(self, result_lines: usize) -> Option<EditTransaction> {
        let first = self.changes.first()?.range().start();
        if result_lines == 0 && self.target.lines == BufferLines::Held {
            let rope = &self.target.rope;
            let last = self.target.line_count() - 1;
            let end = rope.len_chars() - ending_of(self.target, last).len();
            return Some(EditTransaction::removing_every_line(
                first,
                char_range(0, end),
            ));
        }
        Some(
            EditTransaction::new(first, self.changes)
                .expect("the changes of a line difference ascend"),
        )
    }
}

fn char_range(start: usize, end: usize) -> CharRange {
    CharRange::new(
        CharPosition::from_validated(start),
        CharPosition::from_validated(end),
    )
    .expect("a range of two rope positions ascends")
}

#[cfg(test)]
#[path = "difference_tests.rs"]
pub(super) mod tests;
