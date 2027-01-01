//! The report of a host that names one outside change.
//!
//! A host such as Maschine names the path, its own label, and optionally the
//! changed lines after it wrote a file. The model holds facade-validated
//! values only. See `docs/changes.md`.

use std::sync::Arc;

use kvim_core::{LineHunk, LineSpan};
use kvim_path::WorktreeRelativePath;

/// One zero-based inclusive source line range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceChangeRange {
    first_line: usize,
    last_line: usize,
}

impl SourceChangeRange {
    /// Creates a range from facade-validated values.
    #[must_use]
    pub fn new(first_line: usize, last_line: usize) -> Self {
        debug_assert!(
            first_line <= last_line,
            "the facade validates ordered ranges"
        );
        Self {
            first_line,
            last_line,
        }
    }

    /// Returns the first zero-based line.
    #[must_use]
    pub const fn first_line(self) -> usize {
        self.first_line
    }

    /// Returns the last zero-based line.
    #[must_use]
    pub const fn last_line(self) -> usize {
        self.last_line
    }
}

/// One validated report of a host: a contained path, the label of its
/// source, and the changed lines when the host knows them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceReport {
    path: WorktreeRelativePath,
    label: Arc<str>,
    ranges: Vec<SourceChangeRange>,
}

impl SourceReport {
    /// Creates a report from facade-validated values.
    ///
    /// The facade bounds the label. An empty range list names no line, so
    /// the computed hunks stay.
    #[must_use]
    pub fn new(
        path: WorktreeRelativePath,
        label: Arc<str>,
        ranges: Vec<SourceChangeRange>,
    ) -> Self {
        debug_assert!(!label.is_empty(), "the facade rejects an empty label");
        Self {
            path,
            label,
            ranges,
        }
    }

    /// Returns the contained path.
    #[must_use]
    pub const fn path(&self) -> &WorktreeRelativePath {
        &self.path
    }

    /// Returns the label of the source.
    #[must_use]
    pub fn label(&self) -> &Arc<str> {
        &self.label
    }

    /// Returns the ranges of the host in supplied order.
    #[must_use]
    pub fn ranges(&self) -> &[SourceChangeRange] {
        &self.ranges
    }
}

/// Why a report changed no state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceReportRefusal {
    /// The editor already closed.
    NoEditor,
}

/// What one accepted report started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceReportOutcome {
    /// A buffer holds the file, so the check of the loaded buffers runs.
    Checking,
    /// No buffer holds the file, so it entered the change list.
    Listed,
}

/// What the check that one report started found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceReportResult {
    /// The outside change carries the label of the report.
    Labelled,
    /// The file held the text of the buffer, so no change took the label.
    Unchanged,
    /// The buffer opened its large file again. No line difference of a large
    /// file exists, so no change took the label.
    Reloaded,
    /// The check could not read the file, or the buffer kept its own text.
    Failed,
}

/// Returns the hunks that the ranges of a host name, or `None` when a range
/// leaves the text of `line_count` lines.
///
/// The new lines of each hunk are the lines of one range. The old lines are
/// the old lines of the computed hunks that touch it, so `Space gp` still
/// shows the previous text. Without one, the old lines are the empty span in
/// front of the matching old line.
pub(crate) fn host_hunks(
    ranges: &[SourceChangeRange],
    computed: &[LineHunk],
    line_count: usize,
) -> Option<Vec<LineHunk>> {
    if ranges.is_empty() || ranges.iter().any(|range| range.last_line >= line_count) {
        return None;
    }
    let mut sorted = ranges.to_vec();
    sorted.sort_by_key(|range| (range.first_line, range.last_line));
    let hunks = sorted
        .into_iter()
        .map(|range| {
            let (first, end) = (range.first_line, range.last_line + 1);
            let touching = computed
                .iter()
                .filter(|hunk| hunk.new.start <= end && first <= hunk.new.end);
            let old = touching.fold(None, |old: Option<LineSpan>, hunk| {
                Some(old.map_or(hunk.old, |old| {
                    LineSpan::new(old.start.min(hunk.old.start), old.end.max(hunk.old.end))
                }))
            });
            let old = old.unwrap_or_else(|| {
                let start = old_line(computed, first);
                LineSpan::new(start, start)
            });
            LineHunk {
                old,
                new: LineSpan::new(first, end),
            }
        })
        .collect();
    Some(hunks)
}

/// Returns the old line that the new line `line` follows, outside every hunk.
fn old_line(computed: &[LineHunk], line: usize) -> usize {
    let mut old = line;
    for hunk in computed.iter().filter(|hunk| hunk.new.end <= line) {
        old = (old + hunk.old.len()).saturating_sub(hunk.new.len());
    }
    old
}

#[cfg(test)]
#[path = "source_report_tests.rs"]
mod tests;
