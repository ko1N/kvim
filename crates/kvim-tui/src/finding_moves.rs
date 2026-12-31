//! The findings of one server, which follow the edits of the user.
//!
//! A server describes one text, and the user edits on before the next report
//! arrives. Each finding keeps the text that it marks until then, as a Neovim
//! diagnostic follows its extmark. An edit moves the findings by the ranges
//! that it replaced, so no move reads the buffer. An undo and a redo put each
//! finding back exactly, also one whose text the step removed.
//! See `docs/language-services.md`.

use std::collections::BTreeMap;

use kvim_core::{CharRange, HistoryMove, HistoryState, TextBuffer, TextRead};
use kvim_language::{Diagnostic, DocumentPosition, SourceSpan, document_position};

/// Whether the buffer still holds the text that a finding marks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MarkedText {
    /// The buffer holds at least a part of the text.
    Held,
    /// The user removed or replaced the complete text. The finding keeps its
    /// sign, its float, and its count, and a jump passes it, as in Neovim.
    Removed,
}

/// One finding of a server, at the place that the edits moved it to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Finding {
    pub(super) diagnostic: Diagnostic,
    pub(super) text: MarkedText,
}

/// One replaced range of an edit, in protocol positions.
///
/// `old` names the text before the edit, and `new` names the text after the
/// complete edit. The ranges of one edit ascend and do not overlap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Replaced {
    pub(super) old: SourceSpan,
    pub(super) new: SourceSpan,
}

impl Replaced {
    /// Returns the ranges that the last change of `after` replaced.
    ///
    /// `before` is the text in front of that change. The conversion reads the
    /// two ends of each range, and no other text.
    pub(super) fn by_last_change(before: &TextBuffer, after: &TextBuffer) -> TextRead<Vec<Self>> {
        let span = |text: &TextBuffer, range: CharRange| -> TextRead<SourceSpan> {
            Ok(SourceSpan::new(
                document_position(text, range.start())?,
                document_position(text, range.end())?,
            ))
        };
        after
            .text_splices()
            .iter()
            .map(|splice| {
                Ok(Self {
                    old: span(before, splice.removed)?,
                    new: span(after, splice.inserted)?,
                })
            })
            .collect()
    }
}

/// The side that a position takes when text arrives exactly at it.
#[derive(Clone, Copy)]
enum Gravity {
    /// The position stays behind the new text. The start of a finding does.
    Behind,
    /// The position stays in front of the new text. The end of a finding does.
    InFront,
}

/// The place of one finding on one side of an undo step.
#[derive(Clone, Copy, Debug)]
struct Place {
    span: SourceSpan,
    text: MarkedText,
}

/// The places that one undo step cannot compute from its replaced ranges.
///
/// A replaced range that touches a finding loses where the finding was. The
/// step therefore keeps the place of each such finding on both of its sides,
/// by the position of the finding in the list of its server.
#[derive(Debug, Default)]
struct StepPlaces {
    /// The places below the step, which an undo restores.
    below: BTreeMap<usize, Place>,
    /// The places above the step, which a redo restores.
    above: BTreeMap<usize, Place>,
}

/// The findings of the newest set of one server, moved over the later edits.
#[derive(Debug, Default)]
pub(super) struct MovedFindings {
    /// The findings in the order of the set.
    list: Vec<Finding>,
    /// The kept places of each undo step that changed the text since the set
    /// arrived, by the state below the step. The history keeps at most
    /// `UNDO_HISTORY_ENTRIES_MAX` steps, and a step that left it leaves here.
    steps: BTreeMap<HistoryState, StepPlaces>,
    /// The places below the newest step, and the state below it. A transaction
    /// that joins the step reads the place of a finding that it is the first
    /// one to touch.
    open: Option<(HistoryState, Vec<Place>)>,
    /// The greatest state that an edit reached. A transaction reaches a
    /// greater one, and a redo does not.
    newest: Option<HistoryState>,
}

impl MovedFindings {
    /// Takes the findings as their server reported them.
    pub(super) fn reported(diagnostics: &[Diagnostic]) -> Self {
        Self {
            list: diagnostics
                .iter()
                .cloned()
                .map(|diagnostic| Finding {
                    diagnostic,
                    text: MarkedText::Held,
                })
                .collect(),
            ..Self::default()
        }
    }

    /// Returns the findings at their present places, in the order of the set.
    pub(super) fn list(&self) -> &[Finding] {
        &self.list
    }

    /// Moves the findings over one change of the text.
    ///
    /// `replaced` names the ranges of the change, and `crossed` names its
    /// place in the undo history. The cost is one search of `replaced` for
    /// each finding.
    pub(super) fn follow(&mut self, replaced: &[Replaced], crossed: HistoryMove) {
        if self.list.is_empty() {
            return;
        }
        let HistoryMove {
            left,
            reached,
            step: below,
            oldest,
        } = crossed;
        // No undo returns below the oldest step.
        self.steps = self.steps.split_off(&oldest);
        let touched: Vec<usize> = (0..self.list.len())
            .filter(|&index| touches(replaced, self.list[index].diagnostic.span))
            .collect();
        let place = |finding: &Finding| Place {
            span: finding.diagnostic.span,
            text: finding.text,
        };
        if reached < left {
            // An undo. A later redo restores the places above the step.
            self.newest = self.newest.max(Some(left));
            let step = self.steps.entry(below).or_default();
            step.above = touched
                .iter()
                .map(|&index| (index, place(&self.list[index])))
                .collect();
            follow(&mut self.list, replaced);
            for (&index, kept) in &step.below {
                self.list[index].diagnostic.span = kept.span;
                self.list[index].text = kept.text;
            }
            return;
        }
        if self.newest.is_some_and(|newest| reached <= newest) {
            // A redo.
            follow(&mut self.list, replaced);
            if let Some(step) = self.steps.get(&below) {
                for (&index, kept) in &step.above {
                    self.list[index].diagnostic.span = kept.span;
                    self.list[index].text = kept.text;
                }
            }
            return;
        }
        // A transaction. It starts a step, or it joins the newest one.
        self.newest = Some(reached);
        if below == left {
            // The new step replaces every step that a redo could reach.
            self.steps.split_off(&below);
            self.open = Some((below, self.list.iter().map(place).collect()));
        }
        // A step that began before the findings arrived has no place below
        // it, and its undo moves the findings by its ranges alone.
        if let Some((_, places)) = self.open.as_ref().filter(|(open, _)| *open == below) {
            let step = self.steps.entry(below).or_default();
            for index in touched {
                step.below.entry(index).or_insert(places[index]);
            }
        }
        follow(&mut self.list, replaced);
    }
}

/// Reports whether one replaced range touches one span of the old text.
fn touches(replaced: &[Replaced], span: SourceSpan) -> bool {
    let first = replaced.partition_point(|range| range.old.end < span.start);
    replaced
        .get(first)
        .is_some_and(|range| range.old.start <= span.end)
}

/// Moves findings over the replaced ranges of one edit.
///
/// The rules are those of a Neovim extmark with `invalidate`. A position
/// outside the replaced ranges keeps its text. A position inside one moves to
/// the replacement: a start to its end, and an end to its start. Text that
/// arrives at the start of a finding moves the finding, and text that arrives
/// at its end stays outside.
fn follow(findings: &mut [Finding], replaced: &[Replaced]) {
    for finding in findings {
        let span = finding.diagnostic.span;
        let covering = replaced
            .partition_point(|range| range.old.start <= span.start)
            .checked_sub(1)
            .map(|index| replaced[index].old);
        if covering.is_some_and(|old| span.start < old.end && span.end <= old.end) {
            finding.text = MarkedText::Removed;
        }
        let start = moved(span.start, replaced, Gravity::Behind);
        let end = moved(span.end, replaced, Gravity::InFront).max(start);
        finding.diagnostic.span = SourceSpan::new(start, end);
    }
}

/// Returns the place of one position of the old text in the new text.
fn moved(position: DocumentPosition, replaced: &[Replaced], gravity: Gravity) -> DocumentPosition {
    let before = replaced.partition_point(|range| match gravity {
        Gravity::Behind => range.old.start <= position,
        Gravity::InFront => range.old.start < position,
    });
    let Some(range) = before.checked_sub(1).map(|index| replaced[index]) else {
        // Every replaced range starts behind the position.
        return position;
    };
    match gravity {
        Gravity::Behind if position < range.old.end => return range.new.end,
        Gravity::InFront if position <= range.old.end => return range.new.start,
        Gravity::Behind | Gravity::InFront => {}
    }
    // The text between the range and the position is unchanged, so the
    // position keeps its distance from the end of the range.
    let (from, to) = (range.old.end, range.new.end);
    if position.line == from.line {
        let column = to.byte_column + (position.byte_column - from.byte_column);
        DocumentPosition::new(to.line, column)
    } else {
        DocumentPosition::new(to.line + (position.line - from.line), position.byte_column)
    }
}

#[cfg(test)]
#[path = "finding_moves_tests.rs"]
mod tests;
