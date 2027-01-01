//! The edits of the paged storage: transactions, undo steps, and the ranges
//! of the last change.
//!
//! An undo step holds the text states on both sides of it. A state is one
//! pointer to a tree that shares each unchanged node, so a step holds no copy
//! of the text (`docs/large-files.md`). A step also holds the ranges that it
//! replaced, as counts, and the line splices of both directions. So an undo and
//! a redo read no page.

use std::collections::VecDeque;
use std::sync::Arc;

use super::buffer::{BufferVersion, EditError, LineSplice, TextSplice, text_splices};
use super::coordinates::CharPosition;
use super::history::{
    AppliedChange, HistoryMove, HistoryState, Kept, UNDO_HISTORY_ENTRIES_MAX, UndoStepId, compose,
};
use super::paged::{Measure, PagedEditError, PagedText, State};
use super::piece::{Piece, Sums};
use super::piece_tree;
use super::residency::TextRead;
use super::transaction::{CharRange, EditTransaction, TextChange, TransactionError};

/// One undo step: the states on both sides and the ranges between them.
#[derive(Clone, Debug)]
struct Step {
    before: State,
    after: State,
    cursor_before: CharPosition,
    cursor_after: CharPosition,
    /// The replaced ranges, as counts without text.
    changes: Vec<AppliedChange>,
    /// The line splices of a redo and of an undo.
    lines_forward: Vec<LineSplice>,
    lines_backward: Vec<LineSplice>,
    /// The serial of a step that can take further changes.
    serial: Option<u64>,
    /// The states below and above the step.
    below: HistoryState,
    above: HistoryState,
}

/// The combined change of a draft, for its one transaction.
#[derive(Clone, Debug, Default)]
struct Draft {
    /// The changes with their inserted text, from the start of the draft.
    changes: Vec<AppliedChange>,
    cursor_before: Option<CharPosition>,
    /// Whether an undo or a redo left the changes without meaning.
    broken: bool,
}

/// The undo history of one paged text and the ranges of its last change.
#[derive(Clone, Debug)]
pub(super) struct Edits {
    /// The undo steps, oldest first. The steps in front of `applied` are
    /// applied. The bound is [`UNDO_HISTORY_ENTRIES_MAX`]. The steps are
    /// shared, so a copy of the history copies pointers.
    history: VecDeque<Arc<Step>>,
    applied: usize,
    /// The number of applied steps at the saved state, while it is reachable.
    saved: Option<usize>,
    /// The serial of the newest step that can take further changes.
    serial: u64,
    /// The number of text states that the transactions produced.
    states: u64,
    /// The state that the text holds.
    state: HistoryState,
    crossed: Option<HistoryMove>,
    /// The lines and the ranges that the last transaction, undo, or redo
    /// replaced. The changes of that transaction bound both.
    line_splices: Vec<LineSplice>,
    text_splices: Vec<TextSplice>,
    draft: Option<Draft>,
}

impl Edits {
    pub(super) fn new() -> Self {
        Self {
            history: VecDeque::new(),
            applied: 0,
            saved: Some(0),
            serial: 0,
            states: 0,
            state: HistoryState::default(),
            crossed: None,
            line_splices: Vec::new(),
            text_splices: Vec::new(),
            draft: None,
        }
    }

    /// Returns the history of a snapshot, which has no saved state.
    pub(super) fn detached() -> Self {
        Self {
            saved: None,
            ..Self::new()
        }
    }

    /// Ends the step that takes further changes, and the draft. A save that
    /// replaced the file calls it: the next change starts a new step.
    pub(super) fn close_step(&mut self) {
        if let Some(step) = self.history.back_mut().filter(|step| step.serial.is_some()) {
            Arc::make_mut(step).serial = None;
        }
        if let Some(draft) = &mut self.draft {
            draft.broken = true;
        }
    }

    /// Makes `state` the state between the applied steps and the redo steps.
    ///
    /// A save calls it with the state over the new file. The text of both
    /// states is equal, so a redo and an undo then reach the new file.
    pub(super) fn replace_state(&mut self, state: &State) {
        let below = self.applied.checked_sub(1);
        if let Some(step) = below.and_then(|below| self.history.get_mut(below)) {
            Arc::make_mut(step).after = state.clone();
        }
        if let Some(step) = self.history.get_mut(self.applied) {
            Arc::make_mut(step).before = state.clone();
        }
    }

    /// Drops every undo step. The saved state then has no step in front of it.
    pub(super) fn clear(&mut self) {
        self.history.clear();
        self.applied = 0;
        self.saved = Some(0);
    }

    /// Returns the numbers of the files that the states of the steps name.
    pub(super) fn files(&self) -> impl Iterator<Item = u32> + '_ {
        self.history
            .iter()
            .flat_map(|step| [step.before.file, step.after.file])
    }

    pub(super) fn is_modified(&self) -> bool {
        self.saved != Some(self.applied)
    }

    pub(super) const fn mark_saved(&mut self) {
        self.saved = Some(self.applied);
    }

    fn cross(&mut self, reached: HistoryState, step: HistoryState) {
        self.crossed = Some(HistoryMove {
            left: self.state,
            reached,
            step,
            oldest: self.history.front().map_or(reached, |entry| entry.below),
        });
        self.state = reached;
    }

    fn next_state(&mut self) -> HistoryState {
        self.states += 1;
        HistoryState::numbered(self.states)
    }

    fn is_open(&self, serial: u64) -> bool {
        self.applied == self.history.len()
            && self
                .history
                .back()
                .is_some_and(|step| step.serial == Some(serial))
    }

    /// Records one step and discards the redo steps above it.
    fn push(&mut self, mut step: Step) {
        step.below = self.state;
        step.above = self.next_state();
        let (below, above) = (step.below, step.above);
        if self.saved.is_some_and(|saved| saved > self.applied) {
            self.saved = None;
        }
        self.history.truncate(self.applied);
        self.history.push_back(Arc::new(step));
        self.applied += 1;
        if self.history.len() > UNDO_HISTORY_ENTRIES_MAX {
            self.history.pop_front();
            self.applied -= 1;
            self.saved = self.saved.and_then(|saved| saved.checked_sub(1));
        }
        self.cross(above, below);
    }
}

/// One staged transaction: the new state and what the history keeps of it.
struct Staged {
    state: State,
    cursor_after: CharPosition,
    changes: Vec<AppliedChange>,
}

impl PagedText {
    /// Applies one transaction as one state change and one undo step.
    ///
    /// # Errors
    ///
    /// The edit fails with [`NotResident`](crate::NotResident) when it needs a
    /// page that the source does not hold. The inner result is a
    /// [`PagedEditError`] when a range or the cursor falls outside the text,
    /// when the result has no final line terminator, or when the edit touches
    /// the end of a running load. The text stays unchanged in each case.
    pub fn apply(
        &mut self,
        transaction: &EditTransaction,
    ) -> TextRead<Result<BufferVersion, PagedEditError>> {
        let staged = match self.stage(transaction)? {
            Ok(staged) => staged,
            Err(error) => return Ok(Err(error)),
        };
        let (forward, backward) =
            self.splices_between(&self.state, &staged.state, &staged.changes)?;
        let step = Step {
            before: self.state.clone(),
            after: staged.state.clone(),
            cursor_before: transaction.cursor_before(),
            cursor_after: staged.cursor_after,
            changes: staged.changes.clone(),
            lines_forward: forward.clone(),
            lines_backward: backward,
            serial: None,
            below: HistoryState::default(),
            above: HistoryState::default(),
        };
        self.publish(transaction, staged, forward);
        self.edits.push(step);
        self.release_files();
        Ok(Ok(BufferVersion::from_number(self.version)))
    }

    /// Applies one transaction to an undo step that can take further changes.
    ///
    /// The change joins the step that `open` names while that step is still
    /// the newest one. Otherwise it starts a new step. One undo and one redo
    /// cover the complete step, and both put the cursor at the position of its
    /// first transaction.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`PagedText::apply`], and then changes nothing.
    pub fn apply_step(
        &mut self,
        transaction: &EditTransaction,
        open: Option<UndoStepId>,
    ) -> TextRead<Result<UndoStepId, PagedEditError>> {
        let generation = self.generation;
        let open = open.filter(|id| id.generation == generation && self.edits.is_open(id.serial));
        let staged = match self.stage(transaction)? {
            Ok(staged) => staged,
            Err(error) => return Ok(Err(error)),
        };
        let (forward, backward) =
            self.splices_between(&self.state, &staged.state, &staged.changes)?;
        let serial = match open {
            Some(id) => {
                // The step now leads from its first state to the new one.
                let newest = self
                    .edits
                    .history
                    .back()
                    .expect("an open step is the newest");
                let mut changes = newest.changes.clone();
                compose(&mut changes, staged.changes.clone(), Kept::Counts);
                let (step_forward, step_backward) =
                    self.splices_between(&newest.before, &staged.state, &changes)?;
                let edits = &mut self.edits;
                if edits.saved == Some(edits.applied) {
                    edits.saved = None;
                }
                let above = edits.next_state();
                let step = Arc::make_mut(edits.history.back_mut().expect("checked above"));
                step.after = staged.state.clone();
                step.changes = changes;
                step.lines_forward = step_forward;
                step.lines_backward = step_backward;
                step.above = above;
                let below = step.below;
                edits.cross(above, below);
                self.publish(transaction, staged, forward);
                id.serial
            }
            None => {
                self.edits.serial += 1;
                let serial = self.edits.serial;
                let step = Step {
                    before: self.state.clone(),
                    after: staged.state.clone(),
                    cursor_before: transaction.cursor_before(),
                    cursor_after: transaction.cursor_before(),
                    changes: staged.changes.clone(),
                    lines_forward: forward.clone(),
                    lines_backward: backward,
                    serial: Some(serial),
                    below: HistoryState::default(),
                    above: HistoryState::default(),
                };
                self.publish(transaction, staged, forward);
                self.edits.push(step);
                self.release_files();
                serial
            }
        };
        Ok(Ok(UndoStepId { generation, serial }))
    }

    /// Makes one staged transaction the text.
    fn publish(&mut self, transaction: &EditTransaction, staged: Staged, lines: Vec<LineSplice>) {
        if let Some(draft) = &mut self.edits.draft {
            draft
                .cursor_before
                .get_or_insert(transaction.cursor_before());
            let texts = staged
                .changes
                .iter()
                .zip(transaction.changes())
                .map(|(change, text)| AppliedChange {
                    inserted: text.replacement().to_owned(),
                    ..change.clone()
                })
                .collect();
            compose(&mut draft.changes, texts, Kept::Inserted);
        }
        self.edits.text_splices = text_splices(&staged.changes, false);
        self.edits.line_splices = lines;
        self.state = staged.state;
        self.version += 1;
    }

    /// Validates one transaction and builds the state behind it.
    fn stage(&self, transaction: &EditTransaction) -> TextRead<Result<Staged, PagedEditError>> {
        let len_chars = self.len_chars();
        let cursor_before = transaction.cursor_before();
        if cursor_before.get() > len_chars {
            return Ok(Err(EditError::CursorOutOfBounds {
                position: cursor_before.get(),
                len_chars,
            }
            .into()));
        }
        let changes = transaction.changes();
        let last = changes
            .last()
            .expect("a transaction holds at least one change")
            .range();
        if last.end().get() > len_chars {
            return Ok(Err(EditError::RangeOutOfBounds {
                start: last.start().get(),
                end: last.end().get(),
                len_chars,
            }
            .into()));
        }
        if last.end().get() == len_chars {
            if self.loading {
                return Ok(Err(PagedEditError::LoadingEnd));
            }
            if !self.keeps_final_terminator(transaction)? {
                return Ok(Err(EditError::MissingFinalLineTerminator.into()));
            }
        }

        // Stage the complete state. A failed page read leaves the text as it is.
        let mut state = self.state.clone();
        if last.end().get() as u64 > piece_tree::sums(&state.body).chars {
            self.take_tail(&mut state);
        }
        let pages = self.pages();
        let mut body = state.body;
        let mut counts = Vec::with_capacity(changes.len());
        // The changes run in descending order, so each position stays valid.
        for change in changes.iter().rev() {
            let range = change.range();
            let (head, rest) = piece_tree::split(&body, pages, range.start().get() as u64)?;
            let (_, tail) = piece_tree::split(&rest, pages, range.len_chars() as u64)?;
            let added = Piece::added(change.replacement());
            let inserted: u64 = added.iter().map(|piece| piece.sums().chars).sum();
            counts.push(AppliedChange {
                start: range.start().get(),
                new_start: 0,
                removed: String::new(),
                removed_chars: range.len_chars(),
                inserted: String::new(),
                inserted_chars: inserted as usize,
            });
            let head = added.into_iter().fold(head, piece_tree::push);
            body = piece_tree::concat(head, tail);
        }
        counts.reverse();
        let (mut removed, mut inserted) = (0, 0);
        for change in &mut counts {
            change.new_start = change.start + inserted - removed;
            removed += change.removed_chars;
            inserted += change.inserted_chars;
        }
        let newest = counts.last().expect("a transaction holds a change");
        let cursor_after = CharPosition::from_validated(newest.new_start + newest.inserted_chars);
        state.body = body;
        state.no_line = transaction.removes_every_line();
        Ok(Ok(Staged {
            state,
            cursor_after,
            changes: counts,
        }))
    }

    /// Reports whether the text still ends with a line feed after a
    /// transaction whose last change reaches the end of the text.
    fn keeps_final_terminator(&self, transaction: &EditTransaction) -> TextRead<bool> {
        let mut end = self.len_chars();
        for change in transaction.changes().iter().rev() {
            if change.range().end().get() != end {
                break;
            }
            if !change.replacement().is_empty() {
                return Ok(change.replacement().ends_with('\n'));
            }
            end = change.range().start().get();
        }
        if end == 0 {
            return Ok(false);
        }
        let bytes = self.prefix_at_char(end)?.bytes;
        Ok(self.read(bytes - 1..bytes)? == b"\n")
    }

    /// Moves the tail of `state` into its body.
    fn take_tail(&self, state: &mut State) {
        for piece in self.tail(state).into_iter().flatten() {
            state.body = piece_tree::push(state.body.take(), piece);
        }
        // The tail stays open behind the pages of the index, so a file that
        // grows later continues the text. A file without a final line ending
        // got one from the load, which a growth would have to remove.
        if self.loading || self.index.ends_with_line_break() {
            state.tail_start = self.index.text_end().get();
            state.tail_chars_before = self.index.chars();
            state.tail_breaks_before = self.index.line_breaks();
            state.break_before_tail = self.index.ends_with_line_break();
        } else {
            state.open = false;
        }
    }

    /// Returns the line splices that lead from `old` to `new`, and back.
    ///
    /// It reads the pages at the ends of each changed range, in both states.
    fn splices_between(
        &self,
        old: &State,
        new: &State,
        changes: &[AppliedChange],
    ) -> TextRead<(Vec<LineSplice>, Vec<LineSplice>)> {
        let mut forward = Vec::new();
        let mut backward = Vec::new();
        for change in changes {
            let old_range = self.ends_in(old, change.start, change.removed_chars)?;
            let new_range = self.ends_in(new, change.new_start, change.inserted_chars)?;
            let whole_lines = old_range.whole_lines && new_range.whole_lines;
            let (removed, inserted) = (old_range.breaks, new_range.breaks);
            if removed == 0 && inserted == 0 {
                continue;
            }
            forward.push(LineSplice {
                first: new_range.line + usize::from(!whole_lines),
                removed,
                inserted,
            });
            backward.push(LineSplice {
                first: old_range.line + usize::from(!whole_lines),
                removed: inserted,
                inserted: removed,
            });
        }
        Ok((forward, backward))
    }

    /// Measures one range of `state`: its line, its line breaks, and whether
    /// it starts at a line start and is empty or ends behind a line break.
    fn ends_in(&self, state: &State, start: usize, chars: usize) -> TextRead<RangeEnds> {
        let at = |measure, target: usize| -> TextRead<Sums> {
            let prefix = self.prefix_in(state, measure, target as u64)?;
            Ok(prefix.expect("a position of the text splits no character"))
        };
        // A position is a line start when the last line break in front of it
        // ends directly in front of it.
        let is_line_start = |prefix: Sums| -> TextRead<bool> {
            if prefix.breaks == 0 {
                return Ok(prefix.chars == 0);
            }
            Ok(at(Measure::Breaks, prefix.breaks as usize)?.chars == prefix.chars)
        };
        let first = at(Measure::Chars, start)?;
        let last = at(Measure::Chars, start + chars)?;
        let whole_lines = is_line_start(first)? && (chars == 0 || is_line_start(last)?);
        Ok(RangeEnds {
            line: first.breaks as usize,
            breaks: (last.breaks - first.breaks) as usize,
            whole_lines,
        })
    }

    /// Reverses the last applied transaction.
    ///
    /// Returns the cursor position in front of that transaction, or `None`
    /// when the history holds no further step. It reads no page.
    pub fn undo(&mut self) -> Option<CharPosition> {
        let edits = &mut self.edits;
        let step = Arc::clone(edits.history.get(edits.applied.checked_sub(1)?)?);
        edits.applied -= 1;
        edits.cross(step.below, step.below);
        edits.text_splices = text_splices(&step.changes, true);
        edits.line_splices.clone_from(&step.lines_backward);
        if let Some(draft) = &mut edits.draft {
            draft.broken = true;
        }
        self.state = step.before.clone();
        self.enter_file();
        self.version += 1;
        Some(step.cursor_before)
    }

    /// Applies the transaction above the present history position again.
    ///
    /// Returns the cursor position behind that transaction, or `None` when
    /// the history holds no further step. It reads no page.
    pub fn redo(&mut self) -> Option<CharPosition> {
        let edits = &mut self.edits;
        let step = Arc::clone(edits.history.get(edits.applied)?);
        edits.applied += 1;
        edits.cross(step.above, step.below);
        edits.text_splices = text_splices(&step.changes, false);
        edits.line_splices.clone_from(&step.lines_forward);
        if let Some(draft) = &mut edits.draft {
            draft.broken = true;
        }
        self.state = step.after.clone();
        self.enter_file();
        self.version += 1;
        Some(step.cursor_after)
    }

    /// Returns the lines that the last transaction, undo, or redo changed.
    #[must_use]
    pub fn line_splices(&self) -> &[LineSplice] {
        &self.edits.line_splices
    }

    /// Returns the ranges that the last transaction, undo, or redo replaced.
    #[must_use]
    pub fn text_splices(&self) -> &[TextSplice] {
        &self.edits.text_splices
    }

    /// Returns the history states that the last change led from and to.
    #[must_use]
    pub const fn history_move(&self) -> Option<HistoryMove> {
        self.edits.crossed
    }

    /// Starts the record of each later change for one combined transaction.
    ///
    /// A compound command runs on such a copy of the text. The record holds
    /// the text that the command inserts, and no text that it removes.
    pub(super) fn start_draft(&mut self) {
        self.edits.draft = Some(Draft::default());
    }

    /// Returns every change since [`PagedText::start_draft`] as one
    /// transaction, or `None` without a change.
    ///
    /// # Errors
    ///
    /// Returns a [`TransactionError`] when the changes form no transaction, as
    /// after an undo.
    pub(super) fn applied_transaction(&self) -> Result<Option<EditTransaction>, TransactionError> {
        let Some(draft) = &self.edits.draft else {
            return Ok(None);
        };
        let Some(cursor_before) = draft.cursor_before else {
            return Ok(None);
        };
        if draft.broken {
            return Err(TransactionError::Empty);
        }
        let mut changes = Vec::with_capacity(draft.changes.len());
        for change in &draft.changes {
            let range = CharRange::new(
                CharPosition::from_validated(change.start),
                CharPosition::from_validated(change.start + change.removed_chars),
            )?;
            changes.push(TextChange::replace(range, change.inserted.clone()));
        }
        let transaction = EditTransaction::new(cursor_before, changes)?;
        Ok(Some(if self.state.no_line {
            transaction.without_lines()
        } else {
            transaction
        }))
    }
}

/// The measures of one range of a text state.
struct RangeEnds {
    /// The line of the first character.
    line: usize,
    /// The line breaks inside the range.
    breaks: usize,
    /// Whether the range starts at a line start and ends behind a line break.
    whole_lines: bool,
}

#[path = "paged_record.rs"]
mod record;
