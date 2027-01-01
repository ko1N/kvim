//! The operators, the ranges that they act on, and the plan that they produce.
//!
//! An operator alone changes nothing. It needs one [`OperatorRange`], which only
//! a motion or a Visual selection produces, so an operator without a target
//! cannot be applied.

use kvim_core::{
    CharPosition, CharRange, EditTransaction, IndentPolicy, LineIndex, TextBuffer, TextChange,
    TextRead,
};
use kvim_input::{Command, Operator};

use super::cursor::Cursor;
use super::edit::{
    CursorTarget, EditPlan, NextMode, line_content_range, linewise_delete_range, selection_lines,
    whole_lines_range,
};
use super::register::{REGISTER_BYTES_MAX, RegisterValue, RegisterValueError};
use super::selection::Selection;
use super::span::{self, LineBreak};

/// Returns the mode that follows one operator.
const fn next_mode(operator: Operator) -> NextMode {
    match operator {
        Operator::Change => NextMode::Insert,
        Operator::Delete | Operator::Yank => NextMode::Normal,
    }
}

/// How an operator turns one motion into a range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotionKind {
    /// The range stops before the motion target.
    Exclusive,
    /// The range holds the motion target.
    Inclusive,
    /// The range holds every line between the two positions.
    Linewise,
}

/// Returns how an operator treats one motion command.
///
/// Returns `None` for a command that is not a motion, which aborts a pending
/// operator. The half-page and full-page moves are such commands: Vim scrolls
/// with them and takes none of them as a motion.
///
/// # Examples
///
/// ```
/// use kvim_editor::{MotionKind, motion_kind};
/// use kvim_input::Command;
///
/// assert_eq!(motion_kind(Command::MoveNextWordStart), Some(MotionKind::Exclusive));
/// assert_eq!(motion_kind(Command::MoveNextWordEnd), Some(MotionKind::Inclusive));
/// assert_eq!(motion_kind(Command::MoveDown), Some(MotionKind::Linewise));
/// assert_eq!(motion_kind(Command::MoveHalfPageDown), None);
/// assert_eq!(motion_kind(Command::SaveBuffer), None);
/// ```
#[must_use]
pub const fn motion_kind(command: Command) -> Option<MotionKind> {
    match command {
        Command::MoveLeft
        | Command::MoveRight
        | Command::MoveNextWordStart
        | Command::MovePreviousWordStart
        | Command::MoveFirstColumn
        | Command::MoveFirstNonBlank
        | Command::SearchNext
        | Command::SearchPrevious => Some(MotionKind::Exclusive),
        Command::MoveNextWordEnd
        | Command::MoveLastNonBlank
        | Command::MoveLineEnd
        | Command::MoveMatchingBracket => Some(MotionKind::Inclusive),
        Command::MoveDown | Command::MoveUp | Command::MoveFirstLine | Command::MoveLastLine => {
            Some(MotionKind::Linewise)
        }
        _ => None,
    }
}

/// The text that one operator acts on.
///
/// Only [`OperatorRange::from_motion`] and [`OperatorRange::from_selection`]
/// build a range, so every operator carries a target that the buffer produced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OperatorRange {
    /// A run of characters.
    Characterwise(CharRange),
    /// Complete lines.
    Linewise { first: LineIndex, last: LineIndex },
    /// A rectangle of columns over a run of lines.
    Block {
        first_line: LineIndex,
        last_line: LineIndex,
        left: usize,
        right: usize,
    },
}

impl OperatorRange {
    /// Returns the first and the last line that the range touches.
    pub(super) fn lines(self, buffer: &TextBuffer) -> TextRead<(LineIndex, LineIndex)> {
        Ok(match self {
            Self::Characterwise(range) => selection_lines(buffer, Selection::Characterwise(range))?,
            Self::Linewise { first, last } => (first, last),
            Self::Block {
                first_line,
                last_line,
                ..
            } => (first_line, last_line),
        })
    }

    /// Builds the range that one Visual selection names.
    pub(super) fn from_selection(buffer: &TextBuffer, selection: Selection) -> TextRead<Self> {
        Ok(match selection {
            Selection::Characterwise(range) => {
                Self::Characterwise(span::keeping_final_line_break(buffer, range)?)
            }
            Selection::Linewise { first, last } => Self::Linewise { first, last },
            Selection::Block {
                first_line,
                last_line,
                left,
                right,
            } => Self::Block {
                first_line,
                last_line,
                left: left.get(),
                right: right.get(),
            },
        })
    }

    /// Builds the range between the cursor before and after one motion.
    ///
    /// The end rules follow the reference Vim, and `docs/input-actions.md`
    /// records them.
    pub(super) fn from_motion(
        buffer: &TextBuffer,
        operator: Operator,
        before: Cursor,
        after: Cursor,
        kind: MotionKind,
    ) -> TextRead<Self> {
        if kind == MotionKind::Linewise {
            return Ok(Self::Linewise {
                first: before.line().min(after.line()),
                last: before.line().max(after.line()),
            });
        }

        let first = before.position(buffer)?;
        let second = after.position(buffer)?;
        let start = first.min(second);
        let mut end = first.max(second);
        let start_line = buffer.char_to_line(start)?;
        let end_line = buffer.char_to_line(end)?;
        if kind == MotionKind::Inclusive {
            end = span::inclusive_end(buffer, end, LineBreak::Kept)?;
        } else if end_line > start_line && buffer.char_to_column(end)?.get() == 0 {
            // An exclusive end at the first column of a later line moves back
            // to the end of the previous line. A range that also starts inside
            // the indent takes whole lines.
            let previous = buffer
                .line_index(end_line.get() - 1)
                .expect("a later line always follows an earlier line");
            if starts_in_indent(buffer, start)? {
                return Ok(Self::Linewise {
                    first: start_line,
                    last: previous,
                });
            }
            end = span::content_end(buffer, previous)?;
        }
        let range = CharRange::new(start, end).expect("the end does not precede the start");
        Self::characterwise(buffer, operator, range)
    }

    /// Builds the range of a motion or of a text object.
    ///
    /// A delete over several lines that leaves only blanks around it removes the
    /// whole lines, as the reference Vim does.
    pub(super) fn characterwise(
        buffer: &TextBuffer,
        operator: Operator,
        range: CharRange,
    ) -> TextRead<Self> {
        let first = buffer.char_to_line(range.start())?;
        let last = buffer.char_to_line(range.end())?;
        if operator == Operator::Delete
            && last > first
            && starts_in_indent(buffer, range.start())?
            && buffer
                .line_text(last)?
                .chars()
                .skip(buffer.char_to_column(range.end())?.get())
                .all(char::is_whitespace)
        {
            return Ok(Self::Linewise { first, last });
        }
        Ok(Self::Characterwise(range))
    }
}

/// Reports whether only blanks stand before `position` on its line.
fn starts_in_indent(buffer: &TextBuffer, position: CharPosition) -> TextRead<bool> {
    Ok(buffer
        .line_text(buffer.char_to_line(position)?)?
        .chars()
        .take(buffer.char_to_column(position)?.get())
        .all(char::is_whitespace))
}

/// Returns the length of one range of the text, in bytes.
fn byte_len(buffer: &TextBuffer, range: CharRange) -> TextRead<usize> {
    Ok(buffer.char_to_byte(range.end())?.get() - buffer.char_to_byte(range.start())?.get())
}

/// Returns the register value of one range of the text.
///
/// A range above the register limit gives the mark of such a text, and no
/// byte of it is read. So a delete of any size works and fills no register.
fn value_of(
    buffer: &TextBuffer,
    range: CharRange,
    shape: impl FnOnce(String) -> Result<RegisterValue, RegisterValueError>,
) -> TextRead<RegisterValue> {
    if byte_len(buffer, range)? > REGISTER_BYTES_MAX {
        return Ok(RegisterValue::oversized());
    }
    Ok(shape(buffer.range_text(range)?).unwrap_or_else(|_| RegisterValue::oversized()))
}

/// Builds the complete change candidate of one operator over one range.
///
/// The plan holds the transaction, the register value, the cursor result, and
/// the next mode. The caller commits it in one step.
pub(super) fn plan_operator(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    operator: Operator,
    range: OperatorRange,
) -> TextRead<EditPlan> {
    Ok(match range {
        OperatorRange::Characterwise(chars) => plan_characterwise(buffer, cursor, operator, chars)?,
        OperatorRange::Linewise { first, last } => {
            plan_linewise(buffer, indent, cursor, operator, first, last)?
        }
        OperatorRange::Block {
            first_line,
            last_line,
            left,
            right,
        } => plan_block(buffer, cursor, operator, first_line, last_line, left, right)?,
    })
}

fn plan_characterwise(
    buffer: &TextBuffer,
    cursor: Cursor,
    operator: Operator,
    range: CharRange,
) -> TextRead<EditPlan> {
    // An empty range writes no register, so it keeps the clipboard.
    let value = if range.len_chars() > 0 {
        Some(value_of(buffer, range, RegisterValue::characterwise)?)
    } else {
        None
    };
    let start = range.start();
    let target = CursorTarget::At {
        line: buffer.char_to_line(start)?.get(),
        column: buffer.char_to_column(start)?.get(),
    };
    let transaction = match operator {
        Operator::Yank => None,
        Operator::Delete | Operator::Change if range.len_chars() == 0 => None,
        // Undo of a change returns to the place where the typing started.
        Operator::Change => Some(EditTransaction::single(start, TextChange::delete(range))),
        Operator::Delete => Some(EditTransaction::single(
            cursor.position(buffer)?,
            TextChange::delete(range),
        )),
    };
    Ok(EditPlan {
        transaction,
        value,
        cursor: target,
        next_mode: next_mode(operator),
    })
}

fn plan_linewise(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    operator: Operator,
    first: LineIndex,
    last: LineIndex,
) -> TextRead<EditPlan> {
    let lines = whole_lines_range(buffer, first, last)?;
    let value = value_of(buffer, lines, RegisterValue::linewise)?;
    // A delete or a change of a buffer without a line removes nothing, so it
    // keeps the register.
    let empty = buffer.logical_len_bytes() == 0;
    let removed = (!empty).then(|| value.clone());
    Ok(match operator {
        Operator::Yank => EditPlan {
            transaction: None,
            value: Some(value),
            cursor: CursorTarget::At {
                line: first.get(),
                column: cursor.column().get(),
            },
            next_mode: NextMode::Normal,
        },
        Operator::Delete => {
            let range = linewise_delete_range(buffer, first, last)?;
            let every_line = first.get() == 0 && last.get() + 1 == buffer.line_count();
            // One empty line has no character to remove, but a delete of it
            // still leaves a buffer without a line.
            let at = cursor.position(buffer)?;
            let transaction = (range.len_chars() > 0 || (every_line && !empty)).then(|| {
                if every_line {
                    EditTransaction::removing_every_line(at, range)
                } else {
                    EditTransaction::single(at, TextChange::delete(range))
                }
            });
            EditPlan {
                transaction,
                value: removed,
                cursor: CursorTarget::FirstNonBlank { line: first.get() },
                next_mode: NextMode::Normal,
            }
        }
        Operator::Change => {
            // A linewise change keeps one line and its indent, like Vim with
            // automatic indent, so the following insert starts at that indent.
            let rendered = indent.render(indent.measure(&buffer.line_text(first)?).columns);
            let column = rendered.chars().count();
            let range = line_content_range(buffer, first, last)?;
            // Undo returns to the end of the indent that the change keeps.
            let typed_at = buffer
                .char_position(
                    buffer.line_start(first)?.get() + column.min(buffer.line_len_chars(first)?),
                )
                .expect("the column stays inside the line");
            EditPlan {
                transaction: Some(EditTransaction::single(
                    typed_at,
                    TextChange::replace(range, rendered),
                )),
                value: removed,
                cursor: CursorTarget::AfterIndent {
                    line: first.get(),
                    column,
                },
                next_mode: NextMode::Insert,
            }
        }
    })
}

fn plan_block(
    buffer: &TextBuffer,
    cursor: Cursor,
    operator: Operator,
    first_line: LineIndex,
    last_line: LineIndex,
    left: usize,
    right: usize,
) -> TextRead<EditPlan> {
    let mut pieces = Vec::new();
    let mut held = 0;
    let mut changes = Vec::new();
    for index in first_line.get()..=last_line.get() {
        let line = buffer
            .line_index(index)
            .expect("the selection lines come from the buffer");
        let len_chars = buffer.line_len_chars(line)?;
        // A line that is shorter than the block left edge receives no change.
        if len_chars < left {
            pieces.push(String::new());
            continue;
        }
        let columns = span::covered_columns(buffer, line, left, right)?;
        let start = buffer
            .char_position(buffer.line_start(line)?.get() + columns.start)
            .expect("the left edge stays inside the line");
        let end = buffer
            .char_position(buffer.line_start(line)?.get() + columns.end)
            .expect("the right edge clamps to the line length");
        let range = CharRange::new(start, end).expect("the left edge precedes the right edge");
        // A block above the register limit keeps no text of its lines.
        held += byte_len(buffer, range)?;
        if held <= REGISTER_BYTES_MAX {
            pieces.push(buffer.range_text(range)?);
        }
        if range.len_chars() > 0 {
            changes.push(TextChange::delete(range));
        }
    }

    let value = if held <= REGISTER_BYTES_MAX {
        RegisterValue::blockwise(&pieces).unwrap_or_else(|_| RegisterValue::oversized())
    } else {
        RegisterValue::oversized()
    };
    let transaction = match operator {
        Operator::Yank => None,
        // A block larger than the transaction bound applies no change, so the
        // buffer never holds half of a rectangle.
        Operator::Delete => EditTransaction::new(cursor.position(buffer)?, changes).ok(),
        Operator::Change => {
            let columns = span::covered_columns(buffer, first_line, left, right)?;
            let typed_at = buffer
                .char_position(buffer.line_start(first_line)?.get() + columns.start)
                .expect("the block edge stays inside the first line");
            EditTransaction::new(typed_at, changes).ok()
        }
    };
    Ok(EditPlan {
        transaction,
        value: Some(value),
        cursor: CursorTarget::At {
            line: first_line.get(),
            column: left,
        },
        next_mode: next_mode(operator),
    })
}
