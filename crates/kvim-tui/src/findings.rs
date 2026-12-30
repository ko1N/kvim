//! The merged findings of one buffer, indexed by the lines that they cover.
//!
//! A buffer can hold as many findings as the server messages carry. A frame and
//! a key therefore never read the complete list. The index is built once, when
//! a set arrives, and it answers each question from the findings that the
//! question names.
//!
//! A finding follows the edits of the user until its server reports again, as
//! a Neovim diagnostic follows its extmark. See `docs/language-services.md`.

use kvim_language::{Diagnostic, DocumentPosition};

use crate::finding_moves::{Finding, MarkedText};
use crate::language::{DiagnosticJump, DiagnosticSource};
use crate::session::{EditorDiagnosticSummary, diagnostic_summary};

/// The merged findings of one buffer.
#[derive(Debug, Default)]
pub(super) struct FindingIndex {
    /// The findings, ascending by their start positions.
    list: Vec<Finding>,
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
    pub(super) fn new(list: Vec<Finding>) -> Self {
        debug_assert!(
            list.is_sorted_by_key(|finding| finding.diagnostic.span.start),
            "the merge orders the findings by position"
        );
        let mut reach = vec![0; list.len()];
        index(&list, &mut reach);
        Self {
            reach,
            summary: diagnostic_summary(list.iter().map(|finding| &finding.diagnostic)),
            naming: naming(&list),
            list,
        }
    }

    /// Returns every finding, ascending by start position.
    #[cfg(test)]
    pub(super) fn all(&self) -> &[Finding] {
        &self.list
    }

    /// Reports whether the buffer holds no finding.
    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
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
    pub(super) fn overlapping(&self, first: u32, last: u32) -> Vec<&Finding> {
        let mut found = Vec::new();
        search(&self.list, &self.reach, (first, last), &mut found);
        found
    }

    /// Returns the findings whose range holds `position`, in order.
    ///
    /// A finding of removed text answers at the place of that text.
    pub(super) fn at(&self, position: DocumentPosition) -> Vec<&Diagnostic> {
        self.overlapping(position.line, position.line)
            .into_iter()
            .map(|finding| &finding.diagnostic)
            .filter(|diagnostic| diagnostic.span.contains(position))
            .collect()
    }

    /// Returns the position that one jump from `cursor` reaches.
    ///
    /// The jump wraps at both ends, and it passes each finding of removed
    /// text. A list without any other finding reaches no position.
    pub(super) fn jump(
        &self,
        cursor: DocumentPosition,
        jump: DiagnosticJump,
    ) -> Option<DocumentPosition> {
        let held = |finding: &&Finding| finding.text == MarkedText::Held;
        let found = match jump {
            DiagnosticJump::Next => {
                let (before, after) = self.list.split_at(
                    self.list
                        .partition_point(|finding| finding.diagnostic.span.start <= cursor),
                );
                after.iter().chain(before).find(held)
            }
            DiagnosticJump::Previous => {
                let (before, after) = self.list.split_at(
                    self.list
                        .partition_point(|finding| finding.diagnostic.span.start < cursor),
                );
                before.iter().rev().chain(after.iter().rev()).find(held)
            }
        };
        found.map(|finding| finding.diagnostic.span.start)
    }
}

/// Fills the reach of one tree, and returns it.
fn index(list: &[Finding], reach: &mut [u32]) -> u32 {
    if list.is_empty() {
        return 0;
    }
    let middle = list.len() / 2;
    let (left, rest) = reach.split_at_mut(middle);
    let (own, right) = rest.split_at_mut(1);
    own[0] = list[middle]
        .diagnostic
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
    list: &'a [Finding],
    reach: &[u32],
    lines: (u32, u32),
    found: &mut Vec<&'a Finding>,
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
    let finding = &list[middle];
    // The middle entry and every later one start behind the last line.
    if finding.diagnostic.span.start.line > last {
        return read;
    }
    if finding.diagnostic.span.end.line >= first {
        found.push(finding);
    }
    read += search(&list[middle + 1..], &reach[middle + 1..], lines, found);
    read
}

/// Reports whether the findings carry more than one producer name.
///
/// The names count, not the servers: one server reports under more than one
/// name when it separates its own tools. An empty name names nothing.
fn naming(list: &[Finding]) -> DiagnosticSource {
    let mut names = list
        .iter()
        .map(|finding| finding.diagnostic.source.as_str())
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
