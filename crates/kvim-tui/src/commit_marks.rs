//! The commit marks of one buffer: the kind of each changed line.
//!
//! The marks compare a buffer with the text of its file at `HEAD`, so they
//! include the user's own edits. The number column of a changed line takes the
//! color of its kind. The lines of a change beyond the old line count are
//! added. A deletion colors the number of the line after it, or
//! the last line when the deletion ends the text. The model is pure: a worker
//! builds it from the hunks of one line difference. See `docs/changes.md`.

use kvim_core::{HunkKind, LineHunk};

/// One run of changed lines of the buffer, with one kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LineMark {
    /// The first line of the run.
    first: usize,
    /// The line behind the last line of the run.
    end: usize,
    kind: HunkKind,
}

/// The commit marks of one buffer text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LineMarks {
    /// The commit holds no such file, so every line is added.
    AllAdded,
    /// The runs of changed lines, in ascending order and without overlap.
    Runs(Vec<LineMark>),
}

impl LineMarks {
    /// Builds the marks from the hunks between the committed text and the
    /// buffer text of `line_count` lines.
    pub(crate) fn from_hunks(hunks: &[LineHunk], line_count: usize) -> Self {
        let mut runs = Vec::with_capacity(hunks.len());
        for hunk in hunks {
            let kind = hunk.kind();
            let (first, end) = match kind {
                HunkKind::Deleted if line_count == 0 => continue,
                HunkKind::Deleted => {
                    let line = hunk.new.start.min(line_count - 1);
                    (line, line + 1)
                }
                HunkKind::Added => (hunk.new.start, hunk.new.end),
                // The lines of a change beyond the old line count are added,
                // as `gitsigns.nvim` shows them.
                HunkKind::Changed => {
                    let changed = hunk.new.start + hunk.old.len().min(hunk.new.len());
                    if changed < hunk.new.end {
                        runs.push(LineMark {
                            first: hunk.new.start,
                            end: changed,
                            kind,
                        });
                        runs.push(LineMark {
                            first: changed,
                            end: hunk.new.end,
                            kind: HunkKind::Added,
                        });
                        continue;
                    }
                    (hunk.new.start, hunk.new.end)
                }
            };
            // A deletion at the end of the text can mark the last line of the
            // hunk before it, which keeps its own kind.
            if runs.last().is_some_and(|last: &LineMark| last.end > first) {
                continue;
            }
            runs.push(LineMark { first, end, kind });
        }
        Self::Runs(runs)
    }

    /// Returns the kind of one buffer line, or `None` for an unchanged line.
    pub(crate) fn kind(&self, line: usize) -> Option<HunkKind> {
        let runs = match self {
            Self::AllAdded => return Some(HunkKind::Added),
            Self::Runs(runs) => runs,
        };
        let index = runs.partition_point(|run| run.end <= line);
        runs.get(index)
            .filter(|run| run.first <= line)
            .map(|run| run.kind)
    }
}

#[cfg(test)]
#[path = "commit_marks_tests.rs"]
mod tests;
