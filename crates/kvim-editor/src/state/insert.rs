//! The one Insert session, and the change that `.` replays.
//!
//! The session lives inside the Insert variant of [`Modal`], so Insert mode
//! cannot exist without a session, and no pending block insert or repeat count
//! can exist outside one. See `docs/input-actions.md`.
//!
//! The session records typed input as actions, not as the resulting text, as
//! Neovim does. A count and `.` therefore run the same actions again at the new
//! place.

use std::mem;
use std::num::NonZeroU32;

use kvim_core::{
    BufferRevision, EditError, EditTransaction, LineIndex, NotResident, TextBuffer, TextRead,
    UndoStepId,
};
use kvim_input::{Command, Mode, PendingOperator};

use super::super::cursor::{ColumnLimit, Cursor};
use super::super::edit::{self, ADDED_TEXT_BYTES_MAX, AutoIndent, BlockEdge, OpenDirection};
use super::super::grapheme;
use super::super::operator::OperatorRange;
use super::super::span::{self, LineBreak};
use super::super::window::WindowState;
use super::{CommandOutcome, Commits, EditContext, EditingState};

/// The mode, together with the data that only that mode holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum Modal {
    #[default]
    Normal,
    Visual,
    VisualLine,
    VisualBlock,
    Insert(Box<InsertSession>),
}

impl Modal {
    pub(super) const fn mode(&self) -> Mode {
        match self {
            Self::Normal => Mode::Normal,
            Self::Visual => Mode::Visual,
            Self::VisualLine => Mode::VisualLine,
            Self::VisualBlock => Mode::VisualBlock,
            Self::Insert(_) => Mode::Insert,
        }
    }
}

/// One change that `.` can run again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Change {
    /// One command that changes text or enters Insert mode on its own.
    Command {
        command: Command,
        count: Option<NonZeroU32>,
    },
    /// One operator that a motion or a text object completed.
    Operator {
        operator: PendingOperator,
        motion: Command,
        motion_count: Option<NonZeroU32>,
    },
    /// One command over a Visual selection, applied to the same size.
    Selection {
        shape: SelectionShape,
        command: Command,
        /// The count of a block insert, which repeats its input.
        count: Option<NonZeroU32>,
    },
}

impl Change {
    /// The change that enters Insert mode at the cursor and does nothing else.
    pub(super) const PLAIN_INSERT: Self = Self::Command {
        command: Command::InsertBeforeCursor,
        count: None,
    };

    /// Returns the change with the count that `.` received.
    ///
    /// The new count replaces the old one. A Visual change repeats on the same
    /// size and takes no count.
    pub(super) const fn with_count(self, count: NonZeroU32) -> Self {
        match self {
            Self::Command { command, .. } => Self::Command {
                command,
                count: Some(count),
            },
            Self::Operator {
                operator, motion, ..
            } => Self::Operator {
                operator: PendingOperator {
                    count: Some(count),
                    ..operator
                },
                motion,
                motion_count: None,
            },
            Self::Selection { .. } => self,
        }
    }

    /// Returns how often the end of the Insert session runs the typed input,
    /// together with the first run.
    ///
    /// Only the count of an Insert entry command repeats the input. The count of
    /// an operator selects its range instead.
    fn repetitions(self) -> u32 {
        match self {
            Self::Command {
                command:
                    Command::InsertBeforeCursor
                    | Command::InsertAfterCursor
                    | Command::InsertAtFirstNonBlank
                    | Command::InsertAtLineEnd
                    | Command::OpenLineBelow
                    | Command::OpenLineAbove,
                count,
            }
            | Self::Selection {
                command: Command::BlockInsertBefore | Command::BlockInsertAfter,
                count,
                ..
            } => count.map_or(1, NonZeroU32::get),
            Self::Command { .. } | Self::Operator { .. } | Self::Selection { .. } => 1,
        }
    }

    const fn opens_lines(self) -> bool {
        matches!(
            self,
            Self::Command {
                command: Command::OpenLineBelow | Command::OpenLineAbove,
                ..
            }
        )
    }
}

/// The size of one Visual selection, which `.` applies from its own cursor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SelectionShape {
    /// A selection inside one line keeps its number of characters.
    Characters {
        count: usize,
    },
    /// A selection over several lines keeps the number of lines and the column
    /// that it ends in.
    Spanning {
        lines: usize,
        end_column: usize,
    },
    Linewise {
        lines: usize,
    },
    /// `columns` is `None` for a block that reaches every line end.
    Block {
        lines: usize,
        columns: Option<usize>,
    },
}

impl SelectionShape {
    pub(super) fn of(buffer: &TextBuffer, range: OperatorRange) -> TextRead<Self> {
        Ok(match range {
            OperatorRange::Characterwise(range) => {
                let start = buffer.char_to_line(range.start())?.get();
                let last = range.end().get().saturating_sub(1).max(range.start().get());
                let last = buffer
                    .char_position(last)
                    .expect("a character of the range stays inside the buffer");
                let lines = buffer.char_to_line(last)?.get() - start + 1;
                if lines == 1 {
                    Self::Characters {
                        count: range.len_chars(),
                    }
                } else {
                    Self::Spanning {
                        lines,
                        end_column: buffer.char_to_column(last)?.get(),
                    }
                }
            }
            OperatorRange::Linewise { first, last } => Self::Linewise {
                lines: last.get() - first.get() + 1,
            },
            OperatorRange::Block {
                first_line,
                last_line,
                left,
                right,
            } => Self::Block {
                lines: last_line.get() - first_line.get() + 1,
                columns: (right != usize::MAX).then(|| right - left + 1),
            },
        })
    }

    /// Returns the range of this size that starts at the cursor.
    pub(super) fn at(self, buffer: &TextBuffer, cursor: Cursor) -> TextRead<OperatorRange> {
        let first = cursor.line();
        let last_of = |lines: usize| -> LineIndex {
            buffer
                .line_index((first.get() + lines - 1).min(buffer.line_count() - 1))
                .expect("the clamp keeps the line inside the buffer")
        };
        let start = cursor.position(buffer)?;
        let characterwise = |end: usize| -> TextRead<OperatorRange> {
            let end = buffer
                .char_position(end.clamp(start.get(), buffer.len_chars()))
                .expect("the clamp keeps the position inside the buffer");
            let range = kvim_core::CharRange::new(start, end)
                .expect("the clamp keeps the end behind the start");
            Ok(OperatorRange::Characterwise(
                span::keeping_final_line_break(buffer, range)?,
            ))
        };
        Ok(match self {
            Self::Characters { count } => characterwise(start.get() + count)?,
            Self::Spanning { lines, end_column } => {
                let line = last_of(lines);
                let column = end_column.min(buffer.line_len_chars(line)?);
                let at = buffer
                    .char_position(buffer.line_start(line)?.get() + column)
                    .expect("the column stays inside the line");
                characterwise(span::inclusive_end(buffer, at, LineBreak::Taken)?.get())?
            }
            Self::Linewise { lines } => OperatorRange::Linewise {
                first,
                last: last_of(lines),
            },
            Self::Block { lines, columns } => {
                let left = cursor.column().get();
                OperatorRange::Block {
                    first_line: first,
                    last_line: last_of(lines),
                    left,
                    right: columns.map_or(usize::MAX, |columns| left + columns - 1),
                }
            }
        })
    }
}

/// One input of an Insert session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum InsertAction {
    Text(String),
    LineBreak,
    DeleteBackward,
    DeleteWordBackward,
}

/// The input of one Insert session, in the order that it arrived.
///
/// `ADDED_TEXT_BYTES_MAX` bounds the record: each action counts its text, and
/// each other action counts one byte.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Typed {
    Actions {
        actions: Vec<InsertAction>,
        bytes: u64,
    },
    /// The input passed the bound, so no count and no `.` can run it again.
    TooLarge,
}

impl Default for Typed {
    fn default() -> Self {
        Self::Actions {
            actions: Vec::new(),
            bytes: 0,
        }
    }
}

impl Typed {
    /// Adds one action. `removed` is the text that a delete removed.
    fn record(&mut self, action: InsertAction, removed: &str) {
        let Self::Actions { actions, bytes } = self else {
            return;
        };
        match (action, actions.last_mut()) {
            // A delete of typed text takes that text back, which replays to the
            // same result.
            (InsertAction::DeleteBackward, Some(InsertAction::Text(text)))
                if !removed.contains('\n') && text.ends_with(removed) =>
            {
                text.truncate(text.len() - removed.len());
                *bytes -= removed.len() as u64;
                if text.is_empty() {
                    actions.pop();
                }
            }
            (InsertAction::Text(added), Some(InsertAction::Text(text))) => {
                *bytes += added.len() as u64;
                text.push_str(&added);
            }
            (action, _) => {
                *bytes += match &action {
                    InsertAction::Text(text) => text.len() as u64,
                    _ => 1,
                };
                actions.push(action);
            }
        }
        if *bytes > ADDED_TEXT_BYTES_MAX {
            *self = Self::TooLarge;
        }
    }
}

/// The rows of a block insert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BlockRows {
    pub(crate) first_line: usize,
    pub(crate) last_line: usize,
    pub(crate) left: usize,
    /// The right edge column, or `usize::MAX` for a block that reaches every
    /// line end.
    pub(crate) right: usize,
    pub(crate) edge: BlockEdge,
}

/// The command that started a block insert, which decides the cursor after
/// `Esc`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BlockEntry {
    /// `c` leaves the cursor where the typing ends, as every change does.
    Change,
    /// `I` and `A` return to the block start. `A` returns to the column where
    /// it added blanks to a short first row, as Neovim does.
    Insert { padded_at: Option<usize> },
}

/// The block insert that the end of the session applies to the other rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PendingBlock {
    pub(super) rows: BlockRows,
    entry: BlockEntry,
    /// The length of the first row before the input, in characters.
    first_len: usize,
    line_count: usize,
    /// The column of the first input, which the cursor can move to beforehand.
    typed_from: Option<usize>,
}

/// An automatic indent that the user has not used yet.
///
/// The cursor stands behind it, and the line holds `width` blanks in front of
/// the cursor. The next input, a cursor move, or the end of the session consumes
/// the value. These are the only blanks that the session removes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HeldIndent {
    line: usize,
    width: usize,
}

/// One Insert session, from its entry to its end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct InsertSession {
    /// How the session began. A cursor move turns it into a plain insert.
    change: Change,
    register: Option<char>,
    typed: Typed,
    block: Option<PendingBlock>,
    indent: Option<HeldIndent>,
    /// The undo step that further input joins.
    step: Option<UndoStepId>,
    /// The cursor and the text after the last action of the session.
    line: usize,
    column: usize,
    revision: Option<BufferRevision>,
    /// A motion moved the cursor after the last input.
    moved: bool,
}

impl InsertSession {
    /// Reports whether the repeats of the typed input must pass
    /// [`ADDED_TEXT_BYTES_MAX`].
    ///
    /// The growth of one repeat is a lower bound: its typed text, one byte for
    /// each line break, and the line that `o` and `O` open. The product with the
    /// count is checked, so a count of 999,999,999 refuses at once.
    fn repetition_passes_bound(&self, repetitions: u32) -> bool {
        let Typed::Actions { actions, .. } = &self.typed else {
            return true;
        };
        let mut growth = u64::from(self.change.opens_lines());
        for action in actions {
            growth += match action {
                InsertAction::Text(text) => text.len() as u64,
                InsertAction::LineBreak => 1,
                InsertAction::DeleteBackward | InsertAction::DeleteWordBackward => 0,
            };
        }
        growth.saturating_mul(u64::from(repetitions - 1)) > ADDED_TEXT_BYTES_MAX
    }

    pub(super) fn new(change: Change, register: Option<char>) -> Self {
        Self {
            change,
            register,
            typed: Typed::default(),
            block: None,
            indent: None,
            step: None,
            line: 0,
            column: 0,
            revision: None,
            moved: false,
        }
    }

    pub(super) const fn step(&self) -> Option<UndoStepId> {
        self.step
    }

    pub(super) fn set_step(&mut self, step: UndoStepId) {
        self.step = Some(step);
    }

    fn cursor_moved(&self, window: &WindowState) -> bool {
        self.moved
            || window.cursor.line().get() != self.line
            || window.cursor.column().get() != self.column
    }
}

/// The last change, which `.` runs again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Repeat {
    pub(super) change: Change,
    pub(super) register: Option<char>,
    /// The input of the Insert session, when the change entered Insert mode.
    pub(super) typed: Option<Typed>,
}

impl EditingState {
    pub(super) fn session(&mut self) -> Option<&mut InsertSession> {
        match &mut self.modal {
            Modal::Insert(session) => Some(session),
            _ => None,
        }
    }

    /// Replaces the mode. A left Insert session stays available to `.`.
    pub(super) fn set_modal(&mut self, modal: Modal) {
        if let Modal::Insert(session) = mem::replace(&mut self.modal, modal) {
            self.repeat = Some(Repeat {
                change: session.change,
                register: session.register,
                typed: Some(session.typed),
            });
        }
    }

    /// Records the cursor and the text that the session continues from.
    pub(super) fn settle(&mut self, buffer: &TextBuffer, window: &WindowState) {
        if let Some(session) = self.session() {
            session.line = window.cursor.line().get();
            session.column = window.cursor.column().get();
            session.revision = Some(buffer.revision());
        }
    }

    /// Records a motion of the cursor inside Insert mode.
    ///
    /// A motion that moves the cursor starts a new undo step with the next
    /// input. `Home` and `End` do so also without a move, as in Neovim.
    pub(super) fn note_motion(&mut self, command: Command, before: Cursor, after: Cursor) {
        if let Some(session) = self.session()
            && (matches!(command, Command::MoveFirstColumn | Command::MoveLineEnd)
                || (before.line(), before.column()) != (after.line(), after.column()))
        {
            session.moved = true;
        }
        // `Home` and `End` keep the indent also when the cursor does not move.
        if matches!(command, Command::MoveFirstColumn | Command::MoveLineEnd)
            && before.line() == after.line()
        {
            self.take_indent();
        }
    }

    pub(super) fn hold_indent(&mut self, line: usize, width: usize) {
        if let Some(session) = self.session() {
            session.indent = (width > 0).then_some(HeldIndent { line, width });
        }
    }

    pub(super) fn take_indent(&mut self) -> Option<HeldIndent> {
        self.session()?.indent.take()
    }

    /// Settles the held indent against the cursor and reports whether it left
    /// the text.
    ///
    /// The indent stays while the cursor stands behind it. A move to another
    /// line removes it, and a move inside its line keeps its blanks.
    pub(super) fn settle_indent(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
    ) -> TextRead<bool> {
        let Some(session) = self.session() else {
            return Ok(false);
        };
        let Some(held) = session.indent else {
            return Ok(false);
        };
        let cursor = (window.cursor.line().get(), window.cursor.column().get());
        let current = session.revision == Some(context.buffer.revision());
        if current && cursor == (held.line, held.width) {
            return Ok(false);
        }
        session.indent = None;
        Ok(current && cursor.0 != held.line && self.remove_blanks(context, window, held)?)
    }

    /// Removes the held indent at the end of the session, or settles it first
    /// when the cursor moved.
    pub(super) fn finish_indent(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
    ) -> TextRead<bool> {
        if self.settle_indent(context, window)? {
            return Ok(true);
        }
        let revision = context.buffer.revision();
        let Some(held) = self.take_indent() else {
            return Ok(false);
        };
        Ok(self
            .session()
            .is_some_and(|session| session.revision == Some(revision))
            && self.remove_blanks(context, window, held)?)
    }

    /// Removes the blanks of a held indent from a line that holds nothing else.
    fn remove_blanks(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
        held: HeldIndent,
    ) -> TextRead<bool> {
        let Ok(line) = context.buffer.line_index(held.line) else {
            return Ok(false);
        };
        let text = context.buffer.line_text(line)?;
        if text.len() != held.width || !text.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
            return Ok(false);
        }
        let start = context.buffer.line_start(line)?.get();
        let plan =
            edit::plan_delete_range(context.buffer, window.cursor, start, start + held.width)?;
        let removed = self.commit(context, window, plan)? == CommandOutcome::Changed;
        let revision = context.buffer.revision();
        if let Some(session) = self.session() {
            session.revision = Some(revision);
        }
        Ok(removed)
    }

    /// Drops the pending rows after a change that the session did not type.
    pub(super) fn drop_block(&mut self) {
        if let Some(session) = self.session() {
            session.block = None;
        }
    }

    /// Enters Insert mode for the rows of a block, with the cursor already at
    /// the first input position.
    pub(super) fn watch_block(
        &mut self,
        buffer: &TextBuffer,
        rows: BlockRows,
        entry: BlockEntry,
    ) -> TextRead<()> {
        let first = buffer
            .line_index(rows.first_line)
            .expect("the block rows come from the buffer");
        let pending = PendingBlock {
            rows,
            entry,
            first_len: buffer.line_len_chars(first)?,
            line_count: buffer.line_count(),
            typed_from: None,
        };
        if let Some(session) = self.session() {
            session.block = Some(pending);
        }
        Ok(())
    }

    /// Restarts the session when something else moved the cursor or changed the
    /// text since its last action.
    ///
    /// A pointer, a reload, and a formatter can all do so. After a cursor move,
    /// the next input is a plain insert with its own undo step, as in Neovim.
    fn follow_cursor(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
    ) -> TextRead<()> {
        let revision = context.buffer.revision();
        let Some(session) = self.session() else {
            return Ok(());
        };
        if session.revision != Some(revision) {
            session.block = None;
            session.indent = None;
        }
        // A pointer move to another line removes the indent in the old step.
        self.settle_indent(context, window)?;
        let Some(session) = self.session() else {
            return Ok(());
        };
        if session.cursor_moved(window) {
            session.change = Change::PLAIN_INSERT;
            session.register = None;
            session.typed = Typed::default();
            session.step = None;
            session.moved = false;
        }
        self.settle(context.buffer, window);
        Ok(())
    }

    /// Applies one input of the Insert session and records it.
    ///
    /// Outside Insert mode the input changes the text and records nothing.
    pub(super) fn type_action(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
        action: InsertAction,
        auto: AutoIndent,
    ) -> TextRead<CommandOutcome> {
        self.follow_cursor(context, window)?;
        let plan = match &action {
            InsertAction::Text(text) => edit::plan_insert_text(context.buffer, window.cursor, text),
            InsertAction::LineBreak => {
                edit::plan_line_break(context.buffer, context.indent(), window.cursor, auto)
            }
            InsertAction::DeleteBackward => {
                edit::plan_delete_backward(context.buffer, window.cursor)
            }
            InsertAction::DeleteWordBackward => edit::plan_delete_word_backward(
                context.buffer,
                ColumnLimit::AfterLastCharacter,
                window.cursor,
            ),
        }?;
        let mut removed = String::new();
        for change in plan.transaction.iter().flat_map(EditTransaction::changes) {
            removed.push_str(&context.buffer.range_text(change.range())?);
        }
        let column = window.cursor.column().get();
        if let Some(session) = self.session() {
            if let Some(block) = &mut session.block {
                block.typed_from.get_or_insert(column);
            }
            // `Ctrl-W` starts its own undo step, as the Neovim default does.
            if action == InsertAction::DeleteWordBackward && plan.transaction.is_some() {
                session.step = None;
            }
        }
        // Every input uses the held indent. A line break moves it out of the
        // way, and `Backspace` shortens it.
        let held = self.take_indent();
        let outcome = self.commit(context, window, plan)?;
        if let Some(held) = held {
            match &action {
                _ if outcome.refused() => {
                    self.hold_indent(held.line, held.width);
                }
                InsertAction::LineBreak => {
                    self.remove_blanks(context, window, held)?;
                }
                InsertAction::DeleteBackward => self.hold_indent(held.line, held.width - 1),
                InsertAction::Text(_) | InsertAction::DeleteWordBackward => {}
            }
        }
        if outcome == CommandOutcome::Changed
            && let Some(session) = self.session()
        {
            session.typed.record(action, &removed);
        }
        self.settle(context.buffer, window);
        Ok(outcome)
    }

    /// Ends the Insert session, as `Esc` does.
    ///
    /// A count runs the input again, and a block insert writes the input into
    /// its other rows. Both join the last undo step as one change, which
    /// applies completely or not at all. The cursor then moves one character
    /// to the left, or to the block start after a block insert.
    pub(super) fn end_insert(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
    ) -> TextRead<CommandOutcome> {
        let Modal::Insert(session) = &self.modal else {
            self.set_modal(Modal::Normal);
            return Ok(CommandOutcome::Applied);
        };
        let session = session.as_ref().clone();
        let repetitions = if session.cursor_moved(window) {
            1
        } else {
            session.change.repetitions()
        };
        let block = session
            .block
            .filter(|_| session.revision == Some(context.buffer.revision()));
        let mut block_start = None;
        let mut outcome = CommandOutcome::Applied;
        if repetitions == 1 && block.is_none() {
            if self.finish_indent(context, window)? {
                outcome = CommandOutcome::Changed;
            }
        } else if session.repetition_passes_bound(repetitions) {
            // The text of the repeats passes the bound of one change, so the count
            // refuses before any repeat runs.
            outcome = CommandOutcome::Rejected;
        } else {
            outcome = self.staged(context, window, session.step, |state, draft, view| {
                for _ in 1..repetitions {
                    let (revision, cursor) = (draft.buffer.revision(), view.cursor);
                    let repeated = state.run_typed_again(draft, view, &session)?;
                    if repeated.refused() {
                        return Ok(repeated);
                    }
                    // A repeat that changes nothing leaves the same state, so
                    // every further repeat changes nothing as well.
                    if draft.buffer.revision() == revision && view.cursor == cursor {
                        break;
                    }
                }
                state.finish_indent(draft, view)?;
                let Some(block) = block else {
                    return Ok(CommandOutcome::Applied);
                };
                state.write_block(draft, view, block, &mut block_start)
            })?;
        }
        self.set_modal(Modal::Normal);
        // `.` keeps one copy of the input, not the copies that the count ran.
        self.repeat = Some(Repeat {
            change: session.change,
            register: session.register,
            typed: Some(session.typed),
        });
        let cursor = window.cursor;
        window.cursor = match block_start {
            Some((line, column)) => {
                Cursor::clamped(context.buffer, line, column, ColumnLimit::LastCharacter)?
            }
            None => Cursor::clamped(
                context.buffer,
                cursor.line().get(),
                grapheme::column_left(context.buffer, cursor.line(), cursor.column().get(), 1)?,
                ColumnLimit::LastCharacter,
            )?,
        };
        self.reconcile(context, window)?;
        Ok(outcome)
    }

    /// Runs the typed input of a session once more for its count.
    fn run_typed_again(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
        session: &InsertSession,
    ) -> TextRead<CommandOutcome> {
        let Typed::Actions { actions, .. } = &session.typed else {
            return Ok(CommandOutcome::Rejected);
        };
        // Each further `o` or `O` opens its line below the previous one.
        if session.change.opens_lines() {
            let held = self.take_indent();
            let plan = edit::plan_open_line(
                context.buffer,
                context.indent(),
                window.cursor,
                OpenDirection::Below,
                AutoIndent::PreviousLine,
            )?;
            if self.commit(context, window, plan)?.refused() {
                return Ok(CommandOutcome::Rejected);
            }
            if let Some(held) = held {
                self.remove_blanks(context, window, held)?;
            }
            self.settle(context.buffer, window);
        }
        for action in actions {
            let outcome =
                self.type_action(context, window, action.clone(), AutoIndent::PreviousLine)?;
            if outcome.refused() {
                return Ok(outcome);
            }
        }
        Ok(CommandOutcome::Applied)
    }

    /// Writes the text that the first row gained into the other rows.
    ///
    /// Neovim takes the growth of the first row at the insert column. It writes
    /// no other row when the input left that row or added a line. A cursor move
    /// before the first input changes the insert column, as `docs/input-actions.md`
    /// describes.
    fn write_block(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
        block: PendingBlock,
        block_start: &mut Option<(usize, usize)>,
    ) -> TextRead<CommandOutcome> {
        let rows = block.rows;
        if window.cursor.line().get() != rows.first_line
            || context.buffer.line_count() != block.line_count
        {
            return Ok(CommandOutcome::Applied);
        }
        let first = context
            .buffer
            .line_index(rows.first_line)
            .expect("the line count did not change");
        let len = context.buffer.line_len_chars(first)?;
        let Some(grown) = len.checked_sub(block.first_len).filter(|grown| *grown > 0) else {
            return Ok(CommandOutcome::Applied);
        };
        let Some(typed_from) = block.typed_from else {
            return Ok(CommandOutcome::Applied);
        };
        let columns = span::covered_columns(context.buffer, first, rows.left, rows.right)?;
        // The column of the first row that the text comes from, the rows that
        // receive it, and its distance from their block edge.
        let at_typed = BlockRows {
            left: typed_from,
            right: typed_from,
            edge: BlockEdge::Left,
            ..rows
        };
        let (from, target, offset, cursor) = match block.entry {
            BlockEntry::Change => {
                let from = typed_from.max(columns.start);
                (from, rows, from - columns.start, None)
            }
            BlockEntry::Insert { padded_at } => match rows.edge {
                BlockEdge::Left => {
                    let from = typed_from.max(columns.start);
                    (from, rows, from - columns.start, Some(typed_from))
                }
                BlockEdge::Right if rows.right == usize::MAX => {
                    if typed_from >= block.first_len {
                        (block.first_len, rows, 0, Some(columns.start))
                    } else if typed_from >= columns.start {
                        (typed_from, at_typed, 0, Some(columns.start))
                    } else {
                        return Ok(CommandOutcome::Applied);
                    }
                }
                BlockEdge::Right if typed_from <= columns.start => {
                    (typed_from, at_typed, 0, Some(typed_from))
                }
                BlockEdge::Right => (
                    columns.end.min(block.first_len),
                    rows,
                    0,
                    Some(padded_at.unwrap_or(columns.start)),
                ),
            },
        };
        let text: String = context
            .buffer
            .line_text(first)?
            .chars()
            .skip(from)
            .take(grown)
            .collect();
        let Some(plan) =
            edit::plan_block_rows(context.buffer, window.cursor, target, offset, &text)?
        else {
            return Ok(CommandOutcome::Rejected);
        };
        *block_start = cursor.map(|column| (rows.first_line, column));
        self.commit(context, window, plan)
    }

    /// Runs a compound change on a copy of the text and applies it as one
    /// transaction.
    ///
    /// The change applies completely or not at all. It joins the undo step
    /// `step` when that step is still open.
    pub(super) fn staged(
        &mut self,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
        step: Option<UndoStepId>,
        run: impl FnOnce(&mut Self, &mut EditContext<'_>, &mut WindowState) -> TextRead<CommandOutcome>,
    ) -> TextRead<CommandOutcome> {
        let mut draft = context.buffer.draft();
        let mut registers = context.registers.clone();
        let mut state = self.clone();
        let mut view = *window;
        state.commits = Commits::Staged(None);
        let outcome = run(
            &mut state,
            &mut EditContext {
                buffer: &mut draft,
                settings: context.settings,
                search: context.search,
                language_indent_width: context.language_indent_width,
                registers: &mut registers,
            },
            &mut view,
        );
        if !matches!(
            outcome,
            Ok(CommandOutcome::Changed) | Ok(CommandOutcome::Applied)
        ) {
            return outcome;
        }
        let Ok(transaction) = draft.applied_transaction() else {
            return Ok(CommandOutcome::Rejected);
        };
        let changed = transaction.is_some();
        state.commits = self.commits;
        // The result names the one combined change, not the last inner one.
        state.applied.clone_from(&transaction);
        if let Some(transaction) = transaction {
            // A command inside another compound command joins its step.
            let open = match self.commits {
                Commits::Staged(open) => open,
                Commits::Live => step,
            };
            let applied = match context.buffer.apply_step(transaction, open) {
                Ok(applied) => applied,
                Err(EditError::NotResident | EditError::LoadingEnd) => return Err(NotResident),
                Err(_) => return Ok(CommandOutcome::Rejected),
            };
            if matches!(state.commits, Commits::Staged(_)) {
                state.commits = Commits::Staged(Some(applied));
            }
        }
        *self = state;
        *window = view;
        *context.registers = registers;
        if changed {
            Ok(CommandOutcome::Changed)
        } else {
            Ok(CommandOutcome::Applied)
        }
    }
}

#[cfg(test)]
#[path = "insert_tests.rs"]
mod tests;
