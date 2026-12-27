//! The merged findings of one buffer, indexed by the lines that they cover.
//!
//! A buffer can hold as many findings as the server messages carry. A frame and
//! a key therefore never read the complete list. The index is built once, when
//! a set arrives, and it answers each question from the findings that the
//! question names.

use kvim_language::{Diagnostic, DocumentPosition};

use crate::language::{DiagnosticJump, DiagnosticSource};
use crate::session::{EditorDiagnosticSummary, diagnostic_summary};

/// The merged findings of one buffer.
#[derive(Debug, Default)]
pub(super) struct FindingIndex {
    /// The findings, ascending by their start positions.
    list: Vec<Diagnostic>,
    /// The list reads as a balanced tree whose root is its middle entry. Each
    /// value is the last line that any finding of the tree of that entry covers.
    reach: Vec<u32>,
    summary: EditorDiagnosticSummary,
    naming: DiagnosticSource,
}

impl FindingIndex {
    /// The findings of a buffer that no server describes.
    pub(super) const EMPTY: &'static Self = &Self {
        list: Vec::new(),
        reach: Vec::new(),
        summary: EditorDiagnosticSummary {
            errors: 0,
            warnings: 0,
            information: 0,
            hints: 0,
        },
        naming: DiagnosticSource::Hidden,
    };

    /// Indexes one list that ascends by start position.
    pub(super) fn new(list: Vec<Diagnostic>) -> Self {
        debug_assert!(
            list.is_sorted_by_key(|diagnostic| diagnostic.span.start),
            "the merge orders the findings by position"
        );
        let mut reach = vec![0; list.len()];
        index(&list, &mut reach);
        Self {
            reach,
            summary: diagnostic_summary(&list),
            naming: naming(&list),
            list,
        }
    }

    /// Returns every finding, ascending by start position.
    #[cfg(test)]
    pub(super) fn all(&self) -> &[Diagnostic] {
        &self.list
    }

    /// Returns the counts of the findings by severity.
    pub(super) const fn summary(&self) -> EditorDiagnosticSummary {
        self.summary
    }

    /// Returns whether the float names the producer of each finding.
    pub(super) const fn naming(&self) -> DiagnosticSource {
        self.naming
    }

    /// Returns the findings that cover a line from `first` to `last`, in order.
    pub(super) fn overlapping(&self, first: u32, last: u32) -> Vec<&Diagnostic> {
        let mut found = Vec::new();
        search(&self.list, &self.reach, (first, last), &mut found);
        found
    }

    /// Returns the findings whose range holds `position`, in order.
    pub(super) fn at(&self, position: DocumentPosition) -> Vec<&Diagnostic> {
        let mut found = self.overlapping(position.line, position.line);
        found.retain(|diagnostic| diagnostic.span.contains(position));
        found
    }

    /// Returns the position that one jump from `cursor` reaches.
    ///
    /// The jump wraps at both ends, and an empty list reaches no position.
    pub(super) fn jump(
        &self,
        cursor: DocumentPosition,
        jump: DiagnosticJump,
    ) -> Option<DocumentPosition> {
        let found = match jump {
            DiagnosticJump::Next => {
                let after = self
                    .list
                    .partition_point(|diagnostic| diagnostic.span.start <= cursor);
                self.list.get(after).or_else(|| self.list.first())
            }
            DiagnosticJump::Previous => {
                let before = self
                    .list
                    .partition_point(|diagnostic| diagnostic.span.start < cursor);
                before
                    .checked_sub(1)
                    .and_then(|index| self.list.get(index))
                    .or_else(|| self.list.last())
            }
        };
        found.map(|diagnostic| diagnostic.span.start)
    }
}

/// Fills the reach of one tree, and returns it.
fn index(list: &[Diagnostic], reach: &mut [u32]) -> u32 {
    if list.is_empty() {
        return 0;
    }
    let middle = list.len() / 2;
    let (left, rest) = reach.split_at_mut(middle);
    let (own, right) = rest.split_at_mut(1);
    own[0] = list[middle]
        .span
        .end
        .line
        .max(index(&list[..middle], left))
        .max(index(&list[middle + 1..], right));
    own[0]
}

/// Collects the findings of one tree that cover a line of `lines`, and returns
/// the number of entries that the search read.
fn search<'a>(
    list: &'a [Diagnostic],
    reach: &[u32],
    lines: (u32, u32),
    found: &mut Vec<&'a Diagnostic>,
) -> usize {
    let (first, last) = lines;
    if list.is_empty() {
        return 0;
    }
    let middle = list.len() / 2;
    // Every finding of this tree ends before the first line.
    if reach[middle] < first {
        return 1;
    }
    let mut read = 1 + search(&list[..middle], &reach[..middle], lines, found);
    let diagnostic = &list[middle];
    // The middle entry and every later one start behind the last line.
    if diagnostic.span.start.line > last {
        return read;
    }
    if diagnostic.span.end.line >= first {
        found.push(diagnostic);
    }
    read += search(&list[middle + 1..], &reach[middle + 1..], lines, found);
    read
}

/// Reports whether the findings carry more than one producer name.
///
/// The names count, not the servers: one server reports under more than one
/// name when it separates its own tools. An empty name names nothing.
fn naming(list: &[Diagnostic]) -> DiagnosticSource {
    let mut names = list
        .iter()
        .map(|diagnostic| diagnostic.source.as_str())
        .filter(|name| !name.is_empty());
    let Some(first) = names.next() else {
        return DiagnosticSource::Hidden;
    };
    if names.any(|name| name != first) {
        DiagnosticSource::Shown
    } else {
        DiagnosticSource::Hidden
    }
}

#[cfg(test)]
#[path = "findings_tests.rs"]
mod tests;
