//! The three-way merge of a base text, the buffer, and the file.
//!
//! Two line differences from the base, one to the buffer and one to the file,
//! drive the merge (D-020). A change of the file that touches no changed line of
//! the buffer applies. Where both changed the same lines, the buffer keeps its
//! lines and the merge names the conflict. The text gets no conflict marker. See
//! `docs/changes.md`.
//!
//! The functions read no file and hold no clock. A worker calls them, never the
//! event loop. The example
//! [`merge_outside_change.rs`](../examples/merge_outside_change.rs) shows the
//! workflow.

use std::ops::Range;

use super::difference::{ChangeList, LineHunk, LineSpan, ending_of, hunks_of, line_keys};
use crate::{EditTransaction, TextBuffer};

/// Lines that the buffer and the file both changed in different ways.
///
/// The buffer keeps its lines there.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct MergeConflict {
    /// The lines of the base text that both changed.
    pub base: LineSpan,
    /// The lines of the buffer after the merge.
    pub buffer: LineSpan,
    /// The lines of the file.
    pub file: LineSpan,
}

/// The outside part of a three-way merge, staged for the buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreeWayMerge {
    incoming: Vec<LineHunk>,
    conflicts: Vec<MergeConflict>,
    transaction: Option<EditTransaction>,
}

impl ThreeWayMerge {
    /// Returns the changes of the file that the merge applies, in ascending
    /// order.
    ///
    /// `old` names the lines of the buffer before the merge, and `new` names
    /// them after it.
    #[must_use]
    pub fn incoming(&self) -> &[LineHunk] {
        &self.incoming
    }

    /// Returns the conflicts in ascending order.
    #[must_use]
    pub fn conflicts(&self) -> &[MergeConflict] {
        &self.conflicts
    }

    /// Returns the transaction that applies the outside part to the buffer.
    ///
    /// It is `None` when the file adds nothing that the buffer lacks.
    #[must_use]
    pub const fn transaction(&self) -> Option<&EditTransaction> {
        self.transaction.as_ref()
    }
}

/// Merges the change from `base` to `file` into `buffer`.
///
/// `base` is the text of the last load or save, and `buffer` holds the unsaved
/// lines of the user. The transaction applies to `buffer`. Its cursor is the
/// start of its first change. A line whose content stayed in both takes the
/// line ending of the file when the buffer kept the ending of the base.
///
/// # Examples
///
/// ```
/// use kvim_core::{BufferBytesMax, TextBuffer, merge_three_way};
///
/// let limit = BufferBytesMax::default();
/// let base = TextBuffer::from_text("a\nb\nc\nd\n", limit).expect("small");
/// let mut buffer = TextBuffer::from_text("A\nb\nc\nd\n", limit).expect("small");
/// let file = TextBuffer::from_text("a\nb\nc\nD\n", limit).expect("small");
///
/// let merge = merge_three_way(&base, &buffer, &file);
/// assert!(merge.conflicts().is_empty());
/// let transaction = merge.transaction().expect("the file changed a line").clone();
/// buffer.apply(transaction).expect("the transaction fits the buffer");
/// assert_eq!(buffer.file_content().unwrap(), "A\nb\nc\nD\n");
///
/// // Both change the first line, so the buffer keeps its line.
/// let file = TextBuffer::from_text("1\nb\nc\nD\n", limit).expect("small");
/// let merge = merge_three_way(&base, &buffer, &file);
/// assert_eq!(merge.conflicts().len(), 1);
/// assert!(merge.transaction().is_none());
/// ```
#[must_use]
pub fn merge_three_way(base: &TextBuffer, buffer: &TextBuffer, file: &TextBuffer) -> ThreeWayMerge {
    let base_lines = line_keys(base);
    let buffer_lines = line_keys(buffer);
    let file_lines = line_keys(file);
    let ours = hunks_of(&base_lines, &buffer_lines);
    let theirs = hunks_of(&base_lines, &file_lines);

    let mut changes = ChangeList::new(buffer);
    let mut incoming = Vec::new();
    let mut conflicts = Vec::new();
    // The offsets of the buffer, the file, and the merged buffer against the
    // base, in front of the present cluster.
    let mut ours_delta = 0_isize;
    let mut theirs_delta = 0_isize;
    let mut result_delta = 0_isize;
    let mut base_line = 0;

    for cluster in clusters(&ours, &theirs) {
        fix_gap(
            &mut changes,
            base,
            file,
            base_line..cluster.base.start,
            ours_delta,
            theirs_delta,
        );
        let ours_span = shifted(cluster.base, ours_delta, cluster.ours_delta);
        let theirs_span = shifted(cluster.base, theirs_delta, cluster.theirs_delta);
        let result_start = offset(ours_span.start, result_delta);
        match (cluster.ours, cluster.theirs) {
            (true, false) => {}
            (false, true) => {
                changes.replace(ours_span, file, theirs_span);
                incoming.push(LineHunk {
                    old: ours_span,
                    new: LineSpan::new(result_start, result_start + theirs_span.len()),
                });
                result_delta += signed(theirs_span.len()) - signed(ours_span.len());
            }
            _ => {
                let same = buffer_lines[ours_span.start..ours_span.end]
                    == file_lines[theirs_span.start..theirs_span.end];
                if !same {
                    conflicts.push(MergeConflict {
                        base: cluster.base,
                        buffer: LineSpan::new(result_start, result_start + ours_span.len()),
                        file: theirs_span,
                    });
                }
            }
        }
        ours_delta += cluster.ours_delta;
        theirs_delta += cluster.theirs_delta;
        base_line = cluster.base.end;
    }
    fix_gap(
        &mut changes,
        base,
        file,
        base_line..base_lines.len(),
        ours_delta,
        theirs_delta,
    );

    let result_lines = offset(buffer_lines.len(), result_delta);
    ThreeWayMerge {
        incoming,
        conflicts,
        transaction: changes.finish(result_lines),
    }
}

/// Overlapping hunks of the two differences, as one range of the base.
struct Cluster {
    base: LineSpan,
    ours: bool,
    theirs: bool,
    /// The line count change of the buffer hunks in the cluster.
    ours_delta: isize,
    /// The line count change of the file hunks in the cluster.
    theirs_delta: isize,
}

/// Groups the hunks of both differences into ascending, disjoint clusters.
fn clusters(ours: &[LineHunk], theirs: &[LineHunk]) -> Vec<Cluster> {
    let mut tagged: Vec<(LineHunk, bool)> = ours
        .iter()
        .map(|hunk| (*hunk, true))
        .chain(theirs.iter().map(|hunk| (*hunk, false)))
        .collect();
    tagged.sort_by_key(|(hunk, _)| (hunk.old.start, hunk.old.end));

    let mut clusters: Vec<Cluster> = Vec::new();
    for (hunk, is_ours) in tagged {
        let delta = signed(hunk.new.len()) - signed(hunk.old.len());
        let cluster = match clusters.last_mut() {
            Some(last) if touches(last.base, hunk.old) => {
                last.base.end = last.base.end.max(hunk.old.end);
                last
            }
            _ => {
                clusters.push(Cluster {
                    base: hunk.old,
                    ours: false,
                    theirs: false,
                    ours_delta: 0,
                    theirs_delta: 0,
                });
                clusters.last_mut().expect("a cluster was just added")
            }
        };
        if is_ours {
            cluster.ours = true;
            cluster.ours_delta += delta;
        } else {
            cluster.theirs = true;
            cluster.theirs_delta += delta;
        }
    }
    clusters
}

/// Reports whether two base ranges change the same lines.
///
/// An insertion touches a range when it lies inside it or on its border,
/// because the order of the two changes is then unclear.
fn touches(a: LineSpan, b: LineSpan) -> bool {
    let overlap = a.start < b.end && b.start < a.end;
    let a_inside = a.is_empty() && b.start <= a.start && a.start <= b.end;
    let b_inside = b.is_empty() && a.start <= b.start && b.start <= a.end;
    overlap || a_inside || b_inside
}

/// Gives the buffer the line endings that the file changed in lines that
/// neither side changed otherwise.
fn fix_gap(
    changes: &mut ChangeList<'_>,
    base: &TextBuffer,
    file: &TextBuffer,
    lines: Range<usize>,
    ours_delta: isize,
    theirs_delta: isize,
) {
    for line in lines {
        let ours = offset(line, ours_delta);
        let theirs = offset(line, theirs_delta);
        if ending_of(changes.target(), ours) == ending_of(base, line) {
            changes.fix_ending(file, ours, theirs);
        }
    }
}

/// Returns a base span moved into one side by the offsets before and inside it.
fn shifted(span: LineSpan, before: isize, inside: isize) -> LineSpan {
    let start = offset(span.start, before);
    LineSpan::new(start, offset(span.end, before + inside))
}

fn offset(line: usize, delta: isize) -> usize {
    line.checked_add_signed(delta)
        .expect("a line offset stays inside its text")
}

fn signed(count: usize) -> isize {
    isize::try_from(count).expect("a line count fits isize")
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
