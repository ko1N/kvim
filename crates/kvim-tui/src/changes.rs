//! The incoming changes of each buffer: the lines of outside changes that the
//! user did not see yet.
//!
//! An outside change adds the lines of its hunks, and a second change of the
//! same lines joins the first range. Each edit moves the ranges by the lines
//! that it replaced, so no move reads the text. A range whose lines the edit
//! removed ends. A cursor move of the user onto a range ends it, and no timer
//! does. A complete replacement of the text ends every range, because the
//! ranges name the generation that they mark. The model is pure. See
//! `docs/changes.md`.

use std::collections::BTreeMap;

use kvim_core::{BufferGeneration, HunkKind, LineHunk, LineSpan, LineSplice};
use kvim_workspace::BufferId;

/// What one range of lines marks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeKind {
    /// Lines of an outside change that the user did not see yet.
    Incoming,
    /// Lines that the user and the file both changed. The buffer keeps the
    /// lines of the user.
    Conflict,
}

/// One run of lines of the buffer with one kind.
///
/// The run holds at least one line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ChangeRange {
    /// The first line of the run.
    first: usize,
    /// The line behind the last line of the run.
    end: usize,
    kind: ChangeKind,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the keys that move between changes read the runs")
)]
impl ChangeRange {
    /// Returns the first line of the run.
    pub(crate) const fn first(self) -> usize {
        self.first
    }

    /// Returns the line behind the last line of the run.
    pub(crate) const fn end(self) -> usize {
        self.end
    }

    /// Returns what the run marks.
    pub(crate) const fn kind(self) -> ChangeKind {
        self.kind
    }
}

impl ChangeRange {
    const fn holds(self, line: usize) -> bool {
        self.first <= line && line < self.end
    }

    /// Returns the run after one splice, or `None` when the splice removed
    /// every line of it.
    fn after(self, splice: LineSplice) -> Option<Self> {
        let removed_end = splice.first + splice.removed;
        let moved = |line: usize| line - splice.removed + splice.inserted;
        let first = if self.first < splice.first {
            self.first
        } else if self.first >= removed_end {
            moved(self.first)
        } else {
            // The run starts in the removed lines, so its rest follows the
            // inserted lines.
            splice.first + splice.inserted
        };
        let end = if self.end <= splice.first {
            self.end
        } else if self.end > removed_end {
            moved(self.end)
        } else {
            // The run ends in the removed lines, so it keeps its front.
            splice.first
        };
        (first < end).then_some(Self { end, first, ..self })
    }
}

/// The ranges of one buffer text, ascending and without overlap.
#[derive(Clone, Debug, Eq, PartialEq)]
struct BufferChanges {
    generation: BufferGeneration,
    ranges: Vec<ChangeRange>,
}

impl BufferChanges {
    /// Adds one run and joins it with each run that it overlaps or touches.
    ///
    /// Overlapping runs of two kinds join as a conflict. Touching runs join
    /// only when their kinds agree.
    fn add(&mut self, added: ChangeRange) {
        debug_assert!(added.first < added.end, "a run holds at least one line");
        let at = self
            .ranges
            .partition_point(|range| range.first < added.first);
        self.ranges.insert(at, added);
        self.join();
    }

    /// Joins each pair of neighbors that overlaps, or that touches with one kind.
    fn join(&mut self) {
        let mut joined: Vec<ChangeRange> = Vec::with_capacity(self.ranges.len());
        for range in self.ranges.drain(..) {
            if let Some(last) = joined.last_mut() {
                let overlaps = range.first < last.end;
                let touches = range.first == last.end && range.kind == last.kind;
                if overlaps || touches {
                    last.end = last.end.max(range.end);
                    if range.kind != last.kind {
                        last.kind = ChangeKind::Conflict;
                    }
                    continue;
                }
            }
            joined.push(range);
        }
        self.ranges = joined;
    }
}

/// The incoming changes of every loaded buffer.
#[derive(Debug, Default)]
pub(crate) struct IncomingChanges {
    buffers: BTreeMap<BufferId, BufferChanges>,
}

impl IncomingChanges {
    /// Adds the lines of the hunks of one outside change.
    ///
    /// The hunks name lines of the new text of `line_count` lines, and the
    /// ranges already moved over the change. A deletion marks the line after
    /// it, or the last line when it ends the text.
    pub(crate) fn record(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        hunks: &[LineHunk],
        line_count: usize,
    ) {
        for hunk in hunks {
            let (first, end) = match hunk.kind() {
                HunkKind::Deleted if line_count == 0 => continue,
                HunkKind::Deleted => {
                    let line = hunk.new.start.min(line_count - 1);
                    (line, line + 1)
                }
                HunkKind::Added | HunkKind::Changed => (hunk.new.start, hunk.new.end),
            };
            self.add(buffer, generation, first, end, ChangeKind::Incoming);
        }
    }

    /// Marks the lines of each conflict of one merge.
    ///
    /// The spans name lines of the buffer text of `line_count` lines after
    /// the merge. A conflict whose buffer side holds no line marks the line
    /// after it, as a deletion does.
    pub(crate) fn record_conflicts(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        spans: &[LineSpan],
        line_count: usize,
    ) {
        for span in spans {
            let (first, end) = if !span.is_empty() {
                (span.start, span.end)
            } else if line_count == 0 {
                continue;
            } else {
                let line = span.start.min(line_count - 1);
                (line, line + 1)
            };
            self.add(buffer, generation, first, end, ChangeKind::Conflict);
        }
    }

    /// Ends every conflict of one buffer, because a save wrote its lines.
    pub(crate) fn end_conflicts(&mut self, buffer: BufferId) {
        let Some(changes) = self.buffers.get_mut(&buffer) else {
            return;
        };
        changes
            .ranges
            .retain(|range| range.kind != ChangeKind::Conflict);
        if changes.ranges.is_empty() {
            self.buffers.remove(&buffer);
        }
    }

    fn add(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        first: usize,
        end: usize,
        kind: ChangeKind,
    ) {
        let changes = self.buffers.entry(buffer).or_insert_with(|| BufferChanges {
            generation,
            ranges: Vec::new(),
        });
        if changes.generation != generation {
            *changes = BufferChanges {
                generation,
                ranges: Vec::new(),
            };
        }
        changes.add(ChangeRange { first, end, kind });
    }

    /// Moves the ranges of one buffer over the lines that its last change replaced.
    ///
    /// The splices apply in order, as `TextBuffer::line_splices` names them.
    pub(crate) fn follow_edit(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        splices: &[LineSplice],
    ) {
        let Some(changes) = self.buffers.get_mut(&buffer) else {
            return;
        };
        if changes.generation != generation {
            self.buffers.remove(&buffer);
            return;
        }
        for &splice in splices {
            changes.ranges = changes
                .ranges
                .iter()
                .filter_map(|range| range.after(splice))
                .collect();
        }
        changes.join();
        if changes.ranges.is_empty() {
            self.buffers.remove(&buffer);
        }
    }

    /// Ends the incoming range that holds `line`, because the user moved the
    /// cursor onto it.
    ///
    /// A conflict stays, because only its resolution ends it. Returns whether
    /// a range ended.
    pub(crate) fn mark_seen(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        line: usize,
    ) -> bool {
        let Some(changes) = self.buffers.get_mut(&buffer) else {
            return false;
        };
        if changes.generation != generation {
            return false;
        }
        let before = changes.ranges.len();
        changes
            .ranges
            .retain(|range| range.kind == ChangeKind::Conflict || !range.holds(line));
        let ended = changes.ranges.len() != before;
        if changes.ranges.is_empty() {
            self.buffers.remove(&buffer);
        }
        ended
    }

    /// Returns the ranges of one buffer text, ascending and without overlap.
    ///
    /// The ranges of an older generation mark nothing.
    pub(crate) fn ranges(&self, buffer: BufferId, generation: BufferGeneration) -> &[ChangeRange] {
        self.buffers
            .get(&buffer)
            .filter(|changes| changes.generation == generation)
            .map_or(&[], |changes| &changes.ranges)
    }

    /// Forgets the ranges of a closed buffer.
    pub(crate) fn forget(&mut self, buffer: BufferId) {
        self.buffers.remove(&buffer);
    }
}

/// Returns the kind of one line among ascending ranges.
pub(crate) fn kind_of(ranges: &[ChangeRange], line: usize) -> Option<ChangeKind> {
    let at = ranges.partition_point(|range| range.end <= line);
    ranges
        .get(at)
        .filter(|range| range.holds(line))
        .map(|range| range.kind)
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
