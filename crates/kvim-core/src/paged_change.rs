//! The changed range between two states of one paged text.
//!
//! A recovery checkpoint of a large file appends the change since the last
//! checkpoint (`docs/large-files.md`). Both states share each unchanged piece,
//! so a walk over the pieces from both ends finds the changed range without a
//! read of a page. The range can be wider than the smallest change, as when the
//! user typed a text and deleted it again, but it always covers the change.

use super::paged::PagedText;
use super::piece::{Piece, Sums};
use super::piece_tree;

/// The range of characters in which two states of one text differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangedRange {
    /// The first character that differs, in both states.
    pub start: usize,
    /// The characters of the older state from `start` that the change replaced.
    pub removed_chars: usize,
    /// The characters of the newer state from `start` that the change inserted.
    pub inserted_chars: usize,
}

/// Where the bytes of one piece come from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Origin {
    /// The number of the file, as the text counts its files.
    File(u32),
    /// The address of the added text that the piece shares.
    Added(*const u8),
}

/// One piece as a key and its sums. Two spans with an equal origin and an equal
/// start hold the same text over their common length.
#[derive(Clone, Copy, Debug)]
struct Span {
    origin: Origin,
    start: u64,
    sums: Sums,
}

impl Span {
    fn of(piece: &Piece, file: u32) -> Self {
        match piece {
            Piece::File { start, sums, .. } => Self {
                origin: Origin::File(file),
                start: *start,
                sums: *sums,
            },
            Piece::Added { text, start, sums } => Self {
                origin: Origin::Added(text.as_ptr()),
                start: *start as u64,
                sums: *sums,
            },
        }
    }

    const fn end(&self) -> u64 {
        self.start + self.sums.bytes
    }
}

const fn minus(whole: Sums, part: Sums) -> Sums {
    Sums {
        bytes: whole.bytes - part.bytes,
        chars: whole.chars - part.chars,
        breaks: whole.breaks - part.breaks,
    }
}

impl PagedText {
    /// Returns the range in which this text differs from an older state of the
    /// same text, or `None` when both hold the same pieces.
    ///
    /// The older state must hold the load of this one, as
    /// [`PagedText::adopt_load`] gives it. The walk reads no page.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use kvim_core::{ChangedRange, EditTransaction, LineEnding, MemoryPages, PagedText, TextChange};
    ///
    /// let pages = MemoryPages::new(b"one\ntwo\n");
    /// let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    /// text.finish_load();
    /// let older = text.clone();
    ///
    /// let at = text.char_position(4).expect("the position exists");
    /// let end = text.char_position(7).expect("the position exists");
    /// let range = kvim_core::CharRange::new(at, end).expect("the range ascends");
    /// text.apply(&EditTransaction::single(at, TextChange::replace(range, "2")))
    ///     .expect("the pages are resident")
    ///     .expect("the range fits the text");
    ///
    /// let changed = text.changed_since(&older).expect("the texts differ");
    /// assert_eq!(
    ///     changed,
    ///     ChangedRange { start: 4, removed_chars: 3, inserted_chars: 1 }
    /// );
    /// ```
    #[must_use]
    pub fn changed_since(&self, older: &Self) -> Option<ChangedRange> {
        let old_chars = older.len_chars();
        let new_chars = self.len_chars();
        if self.state.no_line || older.state.no_line {
            return (self.state.no_line != older.state.no_line || old_chars != new_chars)
                .then_some(ChangedRange {
                    start: 0,
                    removed_chars: old_chars,
                    inserted_chars: new_chars,
                });
        }
        let old = older.spans();
        let new = self.spans();
        let prefix = common_prefix(&old, &new);
        let room = old_chars.min(new_chars) - prefix;
        let suffix = common_suffix(&old, &new).min(room);
        if prefix == old_chars && prefix == new_chars {
            return None;
        }
        Some(ChangedRange {
            start: prefix,
            removed_chars: old_chars - prefix - suffix,
            inserted_chars: new_chars - prefix - suffix,
        })
    }

    fn spans(&self) -> Vec<Span> {
        let mut spans = Vec::new();
        let file = self.state.file;
        piece_tree::for_each(&self.state.body, &mut |piece: &Piece| {
            spans.push(Span::of(piece, file));
        });
        let tail = self.tail(&self.state);
        spans.extend(tail.iter().flatten().map(|piece| Span::of(piece, file)));
        spans
    }
}

/// Returns the characters at the start that both span lists share.
fn common_prefix(old: &[Span], new: &[Span]) -> usize {
    let (mut old, mut new) = (old.iter().copied(), new.iter().copied());
    let (mut left, mut right) = (old.next(), new.next());
    let mut chars = 0;
    while let (Some(a), Some(b)) = (left, right) {
        if a.origin != b.origin || a.start != b.start {
            break;
        }
        let (short, long, long_is_left) = if a.sums.bytes <= b.sums.bytes {
            (a, b, false)
        } else {
            (b, a, true)
        };
        chars += short.sums.chars as usize;
        let rest = (long.sums.bytes > short.sums.bytes).then(|| Span {
            start: long.start + short.sums.bytes,
            sums: minus(long.sums, short.sums),
            ..long
        });
        if long_is_left {
            left = rest.or_else(|| old.next());
            right = new.next();
        } else {
            left = old.next();
            right = rest.or_else(|| new.next());
        }
    }
    chars
}

/// Returns the characters at the end that both span lists share.
fn common_suffix(old: &[Span], new: &[Span]) -> usize {
    let (mut old, mut new) = (old.iter().rev().copied(), new.iter().rev().copied());
    let (mut left, mut right) = (old.next(), new.next());
    let mut chars = 0;
    while let (Some(a), Some(b)) = (left, right) {
        if a.origin != b.origin || a.end() != b.end() {
            break;
        }
        let (short, long, long_is_left) = if a.sums.bytes <= b.sums.bytes {
            (a, b, false)
        } else {
            (b, a, true)
        };
        chars += short.sums.chars as usize;
        let rest = (long.sums.bytes > short.sums.bytes).then(|| Span {
            sums: minus(long.sums, short.sums),
            ..long
        });
        if long_is_left {
            left = rest.or_else(|| old.next());
            right = new.next();
        } else {
            left = old.next();
            right = rest.or_else(|| new.next());
        }
    }
    chars
}

#[cfg(test)]
#[path = "paged_change_tests.rs"]
mod tests;
