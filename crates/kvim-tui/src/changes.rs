//! The incoming changes of each buffer: the lines of outside changes that the
//! user did not see yet.
//!
//! An outside change adds the lines of its hunks, and a second change of the
//! same lines joins the first range. Each edit moves the ranges by the lines
//! that it replaced, so no move reads the text. A range whose lines the edit
//! removed ends. A cursor move of the user onto a range ends it, and no timer
//! does. A complete replacement of the text ends every range, because the
//! ranges name the generation that they mark. A seen range stops to paint but
//! keeps its previous lines, so `Space gp` still shows them. The model is
//! pure. See `docs/changes.md`.

use std::collections::BTreeMap;
use std::sync::Arc;

use kvim_core::{
    BufferGeneration, CharPosition, CharRange, EditTransaction, HunkKind, LineHunk, LineSpan,
    LineSplice, MergeConflict, TextBuffer, TextChange, TextRead,
};
use kvim_workspace::BufferId;

/// The text that one outside change replaced, and the name of its source.
///
/// The text is a snapshot, so it shares its storage with the buffer.
#[derive(Clone, Debug)]
pub(crate) struct PreviousText {
    text: Arc<TextBuffer>,
    source: Option<Arc<str>>,
}

impl PreviousText {
    /// Creates the previous text of one change.
    ///
    /// The source is the label of a host, or `None` without one.
    pub(crate) const fn new(text: Arc<TextBuffer>, source: Option<Arc<str>>) -> Self {
        Self { text, source }
    }
}

/// Some lines of a previous text.
#[derive(Clone, Debug)]
struct PreviousLines {
    previous: PreviousText,
    lines: LineSpan,
}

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
#[derive(Clone, Debug)]
pub(crate) struct ChangeRange {
    /// The first line of the run.
    first: usize,
    /// The line behind the last line of the run.
    end: usize,
    kind: ChangeKind,
    /// The lines that the run replaced, in the order of the run.
    previous: Vec<PreviousLines>,
}

impl ChangeRange {
    /// Returns the first line of the run.
    pub(crate) const fn first(&self) -> usize {
        self.first
    }

    /// Returns the line behind the last line of the run.
    pub(crate) const fn end(&self) -> usize {
        self.end
    }

    /// Returns what the run marks.
    pub(crate) const fn kind(&self) -> ChangeKind {
        self.kind
    }

    /// Returns at most `lines_max` lines of the text that the run replaced.
    ///
    /// A conflict holds the lines of the file. A run that only added lines
    /// replaced none.
    pub(crate) fn previous_lines(&self, lines_max: usize) -> TextRead<Vec<String>> {
        let mut lines = Vec::new();
        for part in &self.previous {
            let text = &part.previous.text;
            for line in part.lines.start..part.lines.end {
                if lines.len() == lines_max {
                    return Ok(lines);
                }
                let Ok(index) = text.line_index(line) else {
                    break;
                };
                lines.push(text.line_text(index)?);
            }
        }
        Ok(lines)
    }

    /// Returns the whole text that the run replaced, with each line ending.
    ///
    /// A conflict holds the lines of the file. Returns `None` when a previous
    /// text no longer holds the lines of its part, because its base is gone.
    pub(crate) fn previous_text(&self) -> TextRead<Option<String>> {
        let mut text = String::new();
        for part in &self.previous {
            let Some(lines) = lines_text(&part.previous.text, part.lines)? else {
                return Ok(None);
            };
            text.push_str(&lines);
        }
        Ok(Some(text))
    }

    /// Returns the source labels of the run, each one once, in order.
    pub(crate) fn sources(&self) -> Vec<&str> {
        let mut sources: Vec<&str> = Vec::new();
        for part in &self.previous {
            if let Some(source) = part.previous.source.as_deref()
                && !sources.contains(&source)
            {
                sources.push(source);
            }
        }
        sources
    }

    const fn holds(&self, line: usize) -> bool {
        self.first <= line && line < self.end
    }

    const fn overlaps(&self, first: usize, end: usize) -> bool {
        self.first < end && first < self.end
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
#[derive(Clone, Debug)]
struct BufferChanges {
    generation: BufferGeneration,
    ranges: Vec<ChangeRange>,
    /// The incoming runs that the user saw, ascending and without overlap.
    /// They paint nothing and keep their previous lines.
    seen: Vec<ChangeRange>,
}

impl BufferChanges {
    /// Adds one run and joins it with each run that it overlaps or touches.
    ///
    /// Overlapping runs of two kinds join as a conflict. Touching runs join
    /// only when their kinds agree. A seen run that the new run overlaps
    /// ends, because its lines changed again.
    ///
    /// The joined run keeps the previous lines of each part in line order.
    /// A new run that lies wholly inside older runs adds no previous lines,
    /// because the older runs already hold the text before both changes.
    fn add(&mut self, mut added: ChangeRange) {
        debug_assert!(added.first < added.end, "a run holds at least one line");
        self.seen
            .retain(|seen| !seen.overlaps(added.first, added.end));
        let mut covered_to = added.first;
        for range in &self.ranges {
            if range.end <= covered_to {
                continue;
            }
            if range.first > covered_to {
                break;
            }
            covered_to = range.end;
        }
        if covered_to >= added.end {
            added.previous.clear();
        }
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
                    last.previous.extend(range.previous);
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
    /// ranges already moved over the change. The old lines of each hunk name
    /// lines of `previous`. A deletion marks the line after it, or the last
    /// line when it ends the text.
    pub(crate) fn record(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        hunks: &[LineHunk],
        line_count: usize,
        previous: &PreviousText,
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
            let lines = PreviousLines {
                previous: previous.clone(),
                lines: hunk.old,
            };
            self.add(
                buffer,
                generation,
                (first, end),
                ChangeKind::Incoming,
                lines,
            );
        }
    }

    /// Marks the lines of each conflict of one merge.
    ///
    /// The buffer spans name lines of the buffer text of `line_count` lines
    /// after the merge, and the file spans name lines of `file`. A conflict
    /// whose buffer side holds no line marks the line after it, as a deletion
    /// does.
    pub(crate) fn record_conflicts(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        conflicts: &[MergeConflict],
        line_count: usize,
        file: &PreviousText,
    ) {
        for conflict in conflicts {
            let span = conflict.buffer;
            let (first, end) = if !span.is_empty() {
                (span.start, span.end)
            } else if line_count == 0 {
                continue;
            } else {
                let line = span.start.min(line_count - 1);
                (line, line + 1)
            };
            let lines = PreviousLines {
                previous: file.clone(),
                lines: conflict.file,
            };
            self.add(
                buffer,
                generation,
                (first, end),
                ChangeKind::Conflict,
                lines,
            );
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
        self.drop_empty(buffer);
    }

    fn add(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        (first, end): (usize, usize),
        kind: ChangeKind,
        previous: PreviousLines,
    ) {
        let fresh = || BufferChanges {
            generation,
            ranges: Vec::new(),
            seen: Vec::new(),
        };
        let changes = self.buffers.entry(buffer).or_insert_with(fresh);
        if changes.generation != generation {
            *changes = fresh();
        }
        changes.add(ChangeRange {
            first,
            end,
            kind,
            previous: vec![previous],
        });
    }

    /// Moves the ranges of one buffer over the lines that its last change replaced.
    ///
    /// The splices apply in order, as `TextBuffer::line_splices` names them.
    /// The seen ranges move as well.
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
            for ranges in [&mut changes.ranges, &mut changes.seen] {
                *ranges = ranges
                    .drain(..)
                    .filter_map(|range| range.after(splice))
                    .collect();
            }
        }
        changes.join();
        self.drop_empty(buffer);
    }

    /// Ends the incoming range that holds `line`, because the user moved the
    /// cursor onto it.
    ///
    /// A conflict stays, because only its resolution ends it. The range keeps
    /// its previous lines as a seen range. Returns whether a range ended.
    pub(crate) fn mark_seen(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        line: usize,
    ) -> bool {
        self.mark_seen_where(buffer, generation, |range| range.holds(line))
    }

    /// Ends every incoming range of one buffer, as `Space gx` asks.
    ///
    /// Conflicts stay. Returns whether a range ended.
    pub(crate) fn mark_all_seen(&mut self, buffer: BufferId, generation: BufferGeneration) -> bool {
        self.mark_seen_where(buffer, generation, |_| true)
    }

    fn mark_seen_where(
        &mut self,
        buffer: BufferId,
        generation: BufferGeneration,
        seen: impl Fn(&ChangeRange) -> bool,
    ) -> bool {
        let Some(changes) = self.buffers.get_mut(&buffer) else {
            return false;
        };
        if changes.generation != generation {
            return false;
        }
        let (ended, kept): (Vec<_>, Vec<_>) = changes
            .ranges
            .drain(..)
            .partition(|range| range.kind == ChangeKind::Incoming && seen(range));
        changes.ranges = kept;
        let any = !ended.is_empty();
        changes.seen.extend(ended);
        changes.seen.sort_by_key(|range| range.first);
        any
    }

    /// Returns the ranges of one buffer text, ascending and without overlap.
    ///
    /// The ranges of an older generation mark nothing. A seen range is not
    /// among them.
    pub(crate) fn ranges(&self, buffer: BufferId, generation: BufferGeneration) -> &[ChangeRange] {
        self.buffers
            .get(&buffer)
            .filter(|changes| changes.generation == generation)
            .map_or(&[], |changes| &changes.ranges)
    }

    /// Returns the count of incoming ranges of one buffer text that the user
    /// did not see yet. A conflict does not count.
    pub(crate) fn incoming_count(&self, buffer: BufferId, generation: BufferGeneration) -> usize {
        self.ranges(buffer, generation)
            .iter()
            .filter(|range| range.kind == ChangeKind::Incoming)
            .count()
    }

    /// Returns the range that holds one line, a seen one when no other does.
    pub(crate) fn at(
        &self,
        buffer: BufferId,
        generation: BufferGeneration,
        line: usize,
    ) -> Option<&ChangeRange> {
        let changes = self
            .buffers
            .get(&buffer)
            .filter(|changes| changes.generation == generation)?;
        changes
            .ranges
            .iter()
            .chain(&changes.seen)
            .find(|range| range.holds(line))
    }

    /// Forgets the ranges of a closed buffer.
    pub(crate) fn forget(&mut self, buffer: BufferId) {
        self.buffers.remove(&buffer);
    }

    fn drop_empty(&mut self, buffer: BufferId) {
        if self
            .buffers
            .get(&buffer)
            .is_some_and(|changes| changes.ranges.is_empty() && changes.seen.is_empty())
        {
            self.buffers.remove(&buffer);
        }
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

/// Returns the first line of the next or the previous change from `line`.
///
/// The changes ascend as `(first, end)`. The next change starts below the
/// line. The previous change starts above it, so a line inside a change
/// steps to the start of that change. Neither step wraps.
pub(crate) fn step(changes: &[(usize, usize)], line: usize, forward: bool) -> Option<usize> {
    if forward {
        changes
            .iter()
            .map(|change| change.0)
            .find(|&first| first > line)
    } else {
        changes
            .iter()
            .map(|change| change.0)
            .rev()
            .find(|&first| first < line)
    }
}

/// Returns the character position where one line starts, or the end of the
/// text for the line behind the last one.
fn line_position(text: &TextBuffer, line: usize) -> TextRead<Option<CharPosition>> {
    if line == text.line_count() {
        return Ok(text.char_position(text.len_chars()).ok());
    }
    text.line_index(line)
        .ok()
        .map(|index| text.line_start(index))
        .transpose()
}

/// Returns the column of the first non-blank character of one line, or zero
/// for a line that the text does not hold.
pub(crate) fn first_non_blank(text: &TextBuffer, line: usize) -> TextRead<usize> {
    let Ok(index) = text.line_index(line) else {
        return Ok(0);
    };
    Ok(text
        .line_text(index)?
        .chars()
        .take_while(|character| character.is_whitespace())
        .count())
}

/// Returns the text of some lines, with each line ending, or `None` when the
/// text does not hold them.
///
/// The read fails for lines that are not resident.
pub(crate) fn lines_text(text: &TextBuffer, lines: LineSpan) -> TextRead<Option<String>> {
    if lines.start == lines.end {
        return Ok(Some(String::new()));
    }
    let (Some(start), Some(end)) = (
        line_position(text, lines.start)?,
        line_position(text, lines.end)?,
    ) else {
        return Ok(None);
    };
    CharRange::new(start, end)
        .ok()
        .map(|range| text.range_text(range))
        .transpose()
}

/// Builds the transaction that replaces some lines of a text with `lines`.
///
/// `lines` holds whole lines, each with its ending, and takes the line ending
/// of the text. An empty span inserts in front of its line. Returns `None`
/// when the text does not hold the span, or when the transaction changes
/// nothing.
pub(crate) fn replacing_lines(
    text: &TextBuffer,
    cursor: CharPosition,
    span: LineSpan,
    lines: &str,
) -> TextRead<Option<EditTransaction>> {
    let (Some(start), Some(end)) = (
        line_position(text, span.start)?,
        line_position(text, span.end)?,
    ) else {
        return Ok(None);
    };
    let lines = text.line_ending().ending_lines(lines);
    if span.start == span.end && lines.is_empty() {
        return Ok(None);
    }
    if lines.is_empty() && span.start == 0 && span.end == text.line_count() {
        // Every buffer keeps its last line ending, so the delete leaves it.
        let range = end
            .get()
            .checked_sub(1)
            .and_then(|last| text.char_position(last).ok())
            .and_then(|last| CharRange::new(start, last).ok());
        return Ok(range.map(|range| EditTransaction::removing_every_line(cursor, range)));
    }
    let Ok(range) = CharRange::new(start, end) else {
        return Ok(None);
    };
    let change = if lines.is_empty() {
        TextChange::delete(range)
    } else {
        TextChange::replace(range, lines.into_owned())
    };
    Ok(Some(EditTransaction::single(cursor, change)))
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
