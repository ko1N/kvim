//! The bounded undo and redo history of one buffer.
//!
//! The history keeps undo steps in the order that the buffer applied them. One
//! step holds one transaction, or the combined change of several transactions
//! that joined it. The position marks the state between the undo entries below
//! it and the redo entries above it. A new transaction discards the redo
//! entries.

use std::collections::VecDeque;
use std::mem;
use std::sync::Arc;

use super::buffer::{BufferGeneration, BufferLines};
use super::coordinates::CharPosition;

/// The largest number of undo steps that one buffer keeps.
///
/// The value matches the reference Neovim `undolevels` value. The text of the
/// steps has no byte bound of its own: each step holds text that one buffer
/// held, and the step count bounds the steps.
pub const UNDO_HISTORY_ENTRIES_MAX: usize = 1_000;

/// One applied change with the text on both sides of the change.
///
/// `start` addresses the text before the change. `new_start` addresses the text
/// after the change. The two differ when an earlier change of the same
/// transaction moved the position.
#[derive(Clone, Debug)]
pub(super) struct AppliedChange {
    pub(super) start: usize,
    pub(super) new_start: usize,
    pub(super) removed: String,
    pub(super) removed_chars: usize,
    pub(super) inserted: String,
    pub(super) inserted_chars: usize,
}

/// One replaced range, in the text before and in the text after a step.
#[derive(Clone, Copy, Debug)]
pub(super) struct Replaced {
    /// The first character of the range in the text before the step.
    pub(super) old_start: usize,
    /// The length of the range in the text before the step.
    pub(super) old_chars: usize,
    /// The first character of the range in the text after the step.
    pub(super) new_start: usize,
    /// The length of the range in the text after the step.
    pub(super) new_chars: usize,
}

impl AppliedChange {
    /// Returns the range that an apply or a redo of this change replaces.
    pub(super) const fn forward(&self) -> Replaced {
        Replaced {
            old_start: self.start,
            old_chars: self.removed_chars,
            new_start: self.new_start,
            new_chars: self.inserted_chars,
        }
    }

    /// Returns the range that an undo of this change replaces.
    pub(super) const fn backward(&self) -> Replaced {
        Replaced {
            old_start: self.new_start,
            old_chars: self.inserted_chars,
            new_start: self.start,
            new_chars: self.removed_chars,
        }
    }
}

/// The identity of one undo step that can still take further changes.
///
/// [`TextBuffer::apply_step`](crate::TextBuffer::apply_step) returns it. A
/// later call with the same value joins its change to that step, while the step
/// is still the newest one. Every other case starts a new step, so a stale value
/// is safe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UndoStepId {
    pub(super) generation: BufferGeneration,
    pub(super) serial: u64,
}

/// The identity of one text state of the undo history of one buffer.
///
/// Each transaction produces a state with a greater value. An undo and a redo
/// return to a text that the buffer held before, and they name it with the
/// value that it had then. The reference editor names such a state by its
/// change number.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HistoryState(u64);

impl HistoryState {
    /// Names the state that the transaction `number` of one buffer produced.
    pub(super) const fn numbered(number: u64) -> Self {
        Self(number)
    }
}

/// The states that the last change of a buffer led from and to.
///
/// A transaction and a redo reach a greater state, and an undo reaches a
/// smaller one. A caller that keeps data for each undo step uses the move to
/// name the step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryMove {
    /// The state that the buffer left.
    pub left: HistoryState,
    /// The state that the buffer holds now.
    pub reached: HistoryState,
    /// The state below the undo step that the change belongs to. It differs
    /// from both other states for a transaction that joined an open step,
    /// because an undo of that step returns below its first transaction.
    pub step: HistoryState,
    /// The state below the oldest undo step. No undo reaches a smaller one.
    pub oldest: HistoryState,
}

/// One undo step: the net change and the cursor position on both sides of it.
///
/// A step of one transaction holds its changes. A step that several
/// transactions joined holds their combined changes, so it never retains more
/// text than the buffer held before the step plus the buffer holds after it.
#[derive(Clone, Debug)]
pub(super) struct AppliedTransaction {
    pub(super) changes: Vec<AppliedChange>,
    pub(super) cursor_before: CharPosition,
    pub(super) cursor_after: CharPosition,
    pub(super) lines_before: BufferLines,
    pub(super) lines_after: BufferLines,
    /// The serial of a step that can take further changes.
    pub(super) serial: Option<u64>,
    /// The states below and above the step. The history sets both.
    pub(super) below: HistoryState,
    pub(super) above: HistoryState,
}

#[derive(Clone, Debug)]
pub(super) struct UndoHistory {
    /// The steps are shared, so a copy of the history costs no text memory.
    entries: VecDeque<Arc<AppliedTransaction>>,
    position: usize,
    /// The position of the last save, while that position stays in the history.
    saved_position: Option<usize>,
    /// The serial of the newest step that can take further changes.
    serial: u64,
    /// The number of text states that the transactions produced.
    states: u64,
    /// The state that the buffer holds.
    state: HistoryState,
    /// The move of the last change.
    crossed: Option<HistoryMove>,
}

impl UndoHistory {
    pub(super) fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            position: 0,
            saved_position: Some(0),
            serial: 0,
            states: 0,
            state: HistoryState::default(),
            crossed: None,
        }
    }

    /// Returns the move of the last change.
    pub(super) const fn crossed(&self) -> Option<HistoryMove> {
        self.crossed
    }

    /// Moves to one state and records the move.
    fn cross(&mut self, reached: HistoryState, step: HistoryState) {
        self.crossed = Some(HistoryMove {
            left: self.state,
            reached,
            step,
            oldest: self.entries.front().map_or(reached, |entry| entry.below),
        });
        self.state = reached;
    }

    /// Names the text state that a new transaction produced.
    fn next_state(&mut self) -> HistoryState {
        self.states += 1;
        HistoryState(self.states)
    }

    /// Records one applied transaction and discards the redo entries above it.
    pub(super) fn push(&mut self, mut entry: AppliedTransaction) {
        entry.below = self.state;
        entry.above = self.next_state();
        let (below, above) = (entry.below, entry.above);
        if self
            .saved_position
            .is_some_and(|saved| saved > self.position)
        {
            // The discarded redo entries hold the saved state, so the buffer
            // cannot return to it by undo.
            self.saved_position = None;
        }
        for _ in self.position..self.entries.len() {
            self.entries
                .pop_back()
                .expect("the loop runs once for each entry above the position");
        }

        self.entries.push_back(Arc::new(entry));
        self.position = self.entries.len();
        self.enforce_bounds();
        self.cross(above, below);
    }

    /// Returns the serial for a new step that can take further changes.
    pub(super) fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    /// Reports whether the newest applied step carries `serial`.
    pub(super) fn is_open(&self, serial: u64) -> bool {
        self.position == self.entries.len()
            && self
                .entries
                .back()
                .is_some_and(|entry| entry.serial == Some(serial))
    }

    /// Joins one applied transaction to the newest step.
    ///
    /// The caller checks [`UndoHistory::is_open`] first. The saved state is no
    /// longer reachable when the newest step ends there, because the step then
    /// leads past it.
    pub(super) fn join(&mut self, next: AppliedTransaction) {
        if self.saved_position == Some(self.position) {
            self.saved_position = None;
        }
        let above = self.next_state();
        // A copy of the history can share the open step, so the step is copied
        // before it changes.
        let entry = Arc::make_mut(
            self.entries
                .back_mut()
                .expect("an open step is the newest entry"),
        );
        entry.above = above;
        let below = entry.below;
        compose(&mut entry.changes, next.changes, Kept::Both);
        entry.lines_after = next.lines_after;
        self.enforce_bounds();
        self.cross(above, below);
    }

    /// Returns every applied step as one combined change, in order.
    pub(super) fn combined(&self) -> Option<AppliedTransaction> {
        let mut applied = self.entries.iter().take(self.position);
        let mut combined = AppliedTransaction::clone(applied.next()?);
        for entry in applied {
            compose(&mut combined.changes, entry.changes.clone(), Kept::Both);
            combined.lines_after = entry.lines_after;
        }
        Some(combined)
    }

    /// Returns the applied steps below the position, oldest first.
    pub(super) fn applied(
        &self,
    ) -> impl DoubleEndedIterator<Item = &AppliedTransaction> + ExactSizeIterator {
        self.entries.iter().take(self.position).map(Arc::as_ref)
    }

    /// Moves one step back and returns the transaction to reverse.
    pub(super) fn step_back(&mut self) -> Option<&AppliedTransaction> {
        self.position = self.position.checked_sub(1)?;
        let below = self.entries[self.position].below;
        self.cross(below, below);
        Some(&self.entries[self.position])
    }

    /// Moves one step forward and returns the transaction to replay.
    pub(super) fn step_forward(&mut self) -> Option<&AppliedTransaction> {
        let entry = self.entries.get(self.position)?;
        let (below, above) = (entry.below, entry.above);
        self.position += 1;
        self.cross(above, below);
        Some(&self.entries[self.position - 1])
    }

    /// Marks the current position as the saved state.
    pub(super) fn mark_saved(&mut self) {
        self.saved_position = Some(self.position);
    }

    /// Reports whether the buffer differs from the last saved state.
    pub(super) fn is_modified(&self) -> bool {
        self.saved_position != Some(self.position)
    }

    fn enforce_bounds(&mut self) {
        while self.entries.len() > UNDO_HISTORY_ENTRIES_MAX {
            self.entries
                .pop_front()
                .expect("the bound check requires at least one entry");
            self.position -= 1;
            // The oldest state left the history, so a saved state at that
            // position is no longer reachable.
            self.saved_position = match self.saved_position {
                Some(0) | None => None,
                Some(saved) => Some(saved - 1),
            };
        }

        debug_assert!(
            self.position <= self.entries.len(),
            "the position counts the entries below it, so it never exceeds the entry count"
        );
    }
}

/// Returns the byte offset of the character `chars` of a text of `len` characters.
///
/// The walk starts at the nearer end, so typing at the end of a long inserted
/// text costs no scan of that text.
fn byte_of(text: &str, chars: usize, len: usize) -> usize {
    debug_assert!(chars <= len, "the offset stays inside the text");
    if chars == len {
        return text.len();
    }
    let found = if chars > len / 2 {
        text.char_indices().rev().nth(len - chars - 1)
    } else {
        text.char_indices().nth(chars)
    };
    found.expect("the offset names a character of the text").0
}

/// Returns the characters `from..to` of a text of `len` characters.
fn chars_of(text: &str, from: usize, to: usize, len: usize) -> &str {
    &text[byte_of(text, from, len)..byte_of(text, to, len)]
}

/// Combines the changes of a step with the changes that followed it.
///
/// `step` leads from a first text to a second one, and `next` leads from that
/// second text to a third one. Both lists ascend without overlap. The result
/// replaces `step` and leads from the first text to the third one.
pub(super) fn compose(step: &mut Vec<AppliedChange>, next: Vec<AppliedChange>, kept: Kept) {
    // The changes run from the last to the first, so each position still names
    // the second text when its change runs.
    for change in next.into_iter().rev() {
        compose_one(step, change, kept);
    }
}

/// The texts that the changes of one composition hold.
///
/// The rope keeps both texts of a change. The paged storage keeps the counts,
/// because its undo step holds pieces, and a draft of it keeps the inserted
/// text for the one combined transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kept {
    /// The removed and the inserted text.
    Both,
    /// The inserted text alone. The removed text is empty.
    Inserted,
    /// The character counts alone. Both texts are empty.
    Counts,
}

fn compose_one(step: &mut Vec<AppliedChange>, change: AppliedChange, kept: Kept) {
    let at = change.start;
    let end = at + change.removed_chars;
    let grown = change.inserted_chars;
    let shrunk = change.removed_chars;
    let new_end = |existing: &AppliedChange| existing.new_start + existing.inserted_chars;
    // The changes of the step that the new change touches.
    let first = step.partition_point(|existing| new_end(existing) < at);
    let last = step.partition_point(|existing| existing.new_start <= end);
    // Every position of the first text in front of the touched part.
    let old_position = |new_position: usize| {
        step[..first].last().map_or(new_position, |previous| {
            new_position - new_end(previous) + previous.start + previous.removed_chars
        })
    };

    if first == last {
        let start = old_position(at);
        step.insert(
            first,
            AppliedChange {
                start,
                new_start: at,
                ..change
            },
        );
    } else {
        let lo = at.min(step[first].new_start);
        let start = if at < step[first].new_start {
            old_position(at)
        } else {
            step[first].start
        };
        let tail_new_start = step[last - 1].new_start;
        let tail_new_end = new_end(&step[last - 1]);
        let removed_of = |from: usize, to: usize| match kept {
            Kept::Both => chars_of(&change.removed, from - at, to - at, change.removed_chars),
            Kept::Inserted | Kept::Counts => "",
        };

        // The first text holds the removed text of each touched change and the
        // text between them, which the new change removes.
        let mut covered = at;
        let mut removed = String::new();
        let mut removed_chars = 0;
        for existing in &step[first..last] {
            if existing.new_start > covered {
                removed.push_str(removed_of(covered, existing.new_start));
                removed_chars += existing.new_start - covered;
            }
            removed.push_str(&existing.removed);
            removed_chars += existing.removed_chars;
            covered = covered.max(new_end(existing));
        }
        if end > covered {
            removed.push_str(removed_of(covered, end));
            removed_chars += end - covered;
        }

        // The third text keeps the inserted text in front of and behind the
        // new change.
        let kept_front = at.saturating_sub(step[first].new_start);
        let kept_back = tail_new_end.saturating_sub(end);
        let back_from = end.saturating_sub(tail_new_start);
        let inserted = if kept == Kept::Counts {
            String::new()
        } else if last - first == 1 {
            let mut inserted = mem::take(&mut step[first].inserted);
            let len = step[first].inserted_chars;
            let replaced =
                byte_of(&inserted, kept_front, len)..byte_of(&inserted, len - kept_back, len);
            inserted.replace_range(replaced, &change.inserted);
            inserted
        } else {
            let head = &step[first];
            let tail = &step[last - 1];
            let mut inserted =
                chars_of(&head.inserted, 0, kept_front, head.inserted_chars).to_owned();
            inserted.push_str(&change.inserted);
            if kept_back > 0 {
                inserted.push_str(chars_of(
                    &tail.inserted,
                    back_from,
                    tail.inserted_chars,
                    tail.inserted_chars,
                ));
            }
            inserted
        };
        step.splice(
            first..last,
            [AppliedChange {
                start,
                new_start: lo,
                removed,
                removed_chars,
                inserted,
                inserted_chars: kept_front + grown + kept_back,
            }],
        );
    }

    for behind in &mut step[first + 1..] {
        behind.new_start = behind.new_start + grown - shrunk;
    }
}
