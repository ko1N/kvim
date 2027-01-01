//! The resident text of a buffer and the typed result of a read outside it.
//!
//! Resident text is text that the event loop holds in memory at this moment.
//! A read of other text returns [`NotResident`], and the owner of the buffer
//! runs the same read on a worker over a snapshot. `docs/large-files.md` owns
//! the rule.

use std::mem;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;

use super::buffer::LineSplice;

/// The size of one page of text, in bytes.
///
/// A window pins the pages of its visible lines and one page on each side.
///
/// Anchor: a buffer size, not a limit. It is a multiple of the 4 KiB and 16 KiB
/// memory pages of the supported systems (`docs/large-files.md`).
pub const PAGE_BYTES: usize = 64 * 1024;

/// The number of characters above which a line is a long line.
///
/// A frame reads only the visible part of a long line, and a tab in it aligns
/// from the first visible character. A shorter line reads and aligns as a
/// whole. The pages of a window hold each short line completely.
///
/// Anchor: the widest row that a terminal reports, the same bound as a line
/// with colors (`docs/large-files.md`).
pub const LONG_LINE_CHARS: usize = 65_535;

/// The lines of one window and the source columns that it shows of them.
///
/// The pages of a window hold each short line completely. Of a long line they
/// hold its start, its end, and the visible columns, each with one page on each
/// side. See [`LONG_LINE_CHARS`].
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct VisibleText {
    /// The visible lines.
    pub lines: Range<usize>,
    /// The visible source columns of each line.
    pub columns: Range<usize>,
}

/// A read reached text that is not resident.
///
/// No text is lost. The owner of the buffer repeats the read on a worker, where
/// a snapshot holds every line.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("the text is not resident")]
pub struct NotResident;

/// The result of one read of buffer text.
pub type TextRead<T> = Result<T, NotResident>;

/// The mark of a read or an edit that reached the end of a running load.
///
/// A read takes the buffer by shared reference, so the mark is atomic. A copy
/// of the buffer starts without it.
#[derive(Debug, Default)]
pub(super) struct LoadEnd(AtomicBool);

impl LoadEnd {
    pub(super) fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Clone for LoadEnd {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// The line ranges that the owner of a buffer pinned.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct PinnedLines(Vec<Range<usize>>);

/// The lines of a buffer that a read reaches without a wait.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum Resident {
    /// Every line. A new buffer and a snapshot hold this state.
    #[default]
    All,
    /// The pinned line ranges. They ascend, and no two touch.
    ///
    /// The box keeps a buffer without pins as small as it was before.
    Lines(Box<PinnedLines>),
}

impl Resident {
    /// Builds the state from line ranges in any order.
    pub(super) fn pinned(mut ranges: Vec<Range<usize>>) -> Self {
        ranges.retain(|range| range.start < range.end);
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        Self::Lines(Box::new(PinnedLines(merged)))
    }

    /// Reports whether one pinned range holds every line of `lines`.
    pub(super) fn holds(&self, lines: Range<usize>) -> bool {
        match self {
            Self::All => true,
            Self::Lines(ranges) => {
                lines.start >= lines.end
                    || ranges
                        .0
                        .iter()
                        .any(|range| range.start <= lines.start && lines.end <= range.end)
            }
        }
    }

    /// Checks one line range for a read.
    pub(super) fn check(&self, lines: Range<usize>) -> TextRead<()> {
        if self.holds(lines) {
            Ok(())
        } else {
            Err(NotResident)
        }
    }

    /// Moves the pinned ranges with the lines that one change replaced.
    ///
    /// The inserted lines are resident, because the change holds their text.
    pub(super) fn splice(&mut self, splices: &[LineSplice]) {
        let Self::Lines(ranges) = self else {
            return;
        };
        for splice in splices {
            let removed_end = splice.first + splice.removed;
            for range in &mut ranges.0 {
                if range.end < splice.first {
                    continue;
                }
                if range.start > removed_end {
                    range.start = range.start - splice.removed + splice.inserted;
                    range.end = range.end - splice.removed + splice.inserted;
                } else {
                    range.start = range.start.min(splice.first);
                    range.end = range.end.max(removed_end) - splice.removed + splice.inserted;
                }
            }
        }
        *self = Self::pinned(mem::take(&mut ranges.0));
    }
}

#[cfg(test)]
#[path = "residency_tests.rs"]
mod tests;
