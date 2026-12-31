//! The edit plans of a paste: characterwise, linewise, and blockwise values.
//!
//! Every function here is pure, as the functions of [`super`] are.

use std::iter;

use kvim_core::{CharRange, EditTransaction, LineIndex, TextBuffer, TextChange, TextRead};

use super::{
    CursorTarget, EditPlan, NextMode, PastePlacement, char_range, line_at, line_content_range,
    position, whole_lines_range,
};
use crate::cursor::Cursor;
use crate::grapheme;
use crate::register::{REGISTER_BYTES_MAX, RegisterShape, RegisterValue};
use crate::selection::Selection;
use crate::span;

/// Plans one paste of a register value beside the cursor, `times` times.
///
/// Returns `None` when the result passes an editor limit.
pub(crate) fn plan_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
    times: usize,
) -> TextRead<Option<EditPlan>> {
    if value.is_empty() {
        return Ok(Some(EditPlan::unchanged()));
    }
    if value.shape() == RegisterShape::Blockwise {
        let column = paste_column(buffer, cursor, placement)?;
        let first_line = cursor.line().get();
        return plan_block_rows_paste(buffer, cursor, first_line, column, None, value, times);
    }
    let Some(value) = repeated_within_bound(value, times) else {
        return Ok(None);
    };
    Ok(Some(if value.shape() == RegisterShape::Linewise {
        plan_linewise_paste(buffer, cursor, &value, placement)?
    } else {
        plan_characterwise_paste(buffer, cursor, &value, placement)?
    }))
}

/// Plans one paste that replaces a Visual selection.
///
/// The plan writes no register value, so the source register survives the
/// replacement. `docs/input-actions.md` requires that rule. A block selection
/// takes [`plan_block_paste`].
pub(crate) fn plan_visual_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    selection: Selection,
    value: &RegisterValue,
) -> TextRead<EditPlan> {
    let ending = buffer.line_ending().as_str();
    let pasted = buffer.line_ending().ending_lines(value.text());
    let pasted: &str = &pasted;
    Ok(match selection {
        Selection::Linewise { first, last } => {
            let text = match value.shape() {
                RegisterShape::Linewise => pasted.strip_suffix(ending).unwrap_or(pasted).to_owned(),
                RegisterShape::Characterwise | RegisterShape::Blockwise => pasted.to_owned(),
            };
            let range = line_content_range(buffer, first, last)?;
            EditPlan {
                transaction: Some(EditTransaction::single(
                    cursor.position(buffer)?,
                    TextChange::replace(range, text),
                )),
                value: None,
                cursor: CursorTarget::FirstNonBlank { line: first.get() },
                next_mode: NextMode::Normal,
            }
        }
        Selection::Characterwise(selected) => {
            let range = span::keeping_final_line_break(buffer, selected)?;
            // A linewise value keeps its own lines, so the replacement opens a
            // new line before the pasted lines and leaves the rest behind them.
            // Where the selection reaches the final line break, that break
            // already ends the last pasted line.
            let text = match value.shape() {
                RegisterShape::Linewise if range != selected => {
                    format!("{ending}{}", pasted.strip_suffix(ending).unwrap_or(pasted))
                }
                RegisterShape::Linewise => format!("{ending}{pasted}"),
                RegisterShape::Characterwise | RegisterShape::Blockwise => pasted.to_owned(),
            };
            let end = range.start().get() + text.chars().count();
            EditPlan {
                transaction: Some(EditTransaction::single(
                    cursor.position(buffer)?,
                    TextChange::replace(range, text),
                )),
                value: None,
                cursor: CursorTarget::Position(end.saturating_sub(1)),
                next_mode: NextMode::Normal,
            }
        }
        Selection::Block { .. } => {
            debug_assert!(false, "a block selection pastes through `plan_block_paste`");
            EditPlan::unchanged()
        }
    })
}

/// Returns the column where a paste beside the cursor inserts.
fn paste_column(buffer: &TextBuffer, cursor: Cursor, placement: PastePlacement) -> TextRead<usize> {
    let column = cursor.column().get();
    Ok(match placement {
        PastePlacement::Before => column,
        PastePlacement::After => grapheme::boundary_at_or_after(buffer, cursor.line(), column + 1)?,
    })
}

fn plan_characterwise_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
) -> TextRead<EditPlan> {
    let line = cursor.line();
    let column = paste_column(buffer, cursor, placement)?;
    let at = position(buffer, buffer.line_start(line)?.get() + column);
    let text = buffer.line_ending().ending_lines(value.text());
    let end = at.get() + text.chars().count();
    Ok(EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer)?,
            TextChange::insert(at, text),
        )),
        value: None,
        cursor: CursorTarget::Position(end.saturating_sub(1)),
        next_mode: NextMode::Keep,
    })
}

fn plan_linewise_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
) -> TextRead<EditPlan> {
    let line = cursor.line();
    let around = whole_lines_range(buffer, line, line)?;
    let (at, first_line) = match placement {
        PastePlacement::Before => (around.start(), line.get()),
        PastePlacement::After => (around.end(), line.get() + 1),
    };
    let at = at.get();
    let text = buffer.line_ending().ending_lines(value.text()).into_owned();
    let at = position(buffer, at);
    Ok(EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer)?,
            TextChange::insert(at, text),
        )),
        value: None,
        cursor: CursorTarget::FirstNonBlank { line: first_line },
        next_mode: NextMode::Keep,
    })
}

/// The rows of a Visual block that a paste replaces.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReplacedBlock {
    /// The first selected line.
    pub(crate) first_line: usize,
    /// The last selected line.
    pub(crate) last_line: usize,
    /// The left column of the block.
    pub(crate) left: usize,
    /// The right column of the block, or [`usize::MAX`] after `$`.
    pub(crate) right: usize,
}

/// Plans one paste that replaces a Visual block, as Neovim does.
///
/// The block goes away, and the register value takes its left column. A block
/// value replaces the rows one by one and continues below the selection. A
/// value of one line goes into every row that reaches the left column, and a
/// value of several lines goes into the first row. A linewise value goes before
/// the first selected line.
///
/// Returns `None` when the result passes an editor limit, so no part of the
/// paste applies.
pub(crate) fn plan_block_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    block: ReplacedBlock,
    value: &RegisterValue,
    times: usize,
) -> TextRead<Option<EditPlan>> {
    if value.shape() == RegisterShape::Blockwise {
        return plan_block_rows_paste(
            buffer,
            cursor,
            block.first_line,
            block.left,
            Some(block),
            value,
            times,
        );
    }

    let Some(value) = repeated_within_bound(value, times) else {
        return Ok(None);
    };
    let text = buffer.line_ending().ending_lines(value.text());
    let linewise = value.shape() == RegisterShape::Linewise;
    let several_lines = value.text().contains('\n');
    let mut changes = Vec::new();
    let mut inserted_bytes = 0_usize;
    let mut position_after = CursorTarget::At {
        line: block.first_line,
        column: block.left,
    };

    for index in block.first_line..=block.last_line {
        let line = line_at(buffer, index);
        let removed = removed_of_row(buffer, line, block)?;
        let first = index == block.first_line;
        // A short row receives no text. A value of several lines and a linewise
        // value go into the text once.
        let insert =
            !linewise && buffer.line_len_chars(line)? >= block.left && (first || !several_lines);
        if insert {
            inserted_bytes = inserted_bytes.saturating_add(text.len());
            if inserted_bytes > REGISTER_BYTES_MAX {
                return Ok(None);
            }
            let range = match removed {
                Some(range) => range,
                None => {
                    let at = buffer.line_start(line)?.get() + block.left;
                    char_range(buffer, at, at)
                }
            };
            changes.push(TextChange::replace(range, text.as_ref()));
            if first && !several_lines {
                position_after = CursorTarget::At {
                    line: block.first_line,
                    column: (block.left + text.chars().count()).saturating_sub(1),
                };
            }
            continue;
        }
        if linewise && first {
            let start = buffer.line_start(line)?.get();
            match removed {
                // One change covers the insertion and a removal at the line
                // start.
                Some(range) if range.start().get() == start => {
                    changes.push(TextChange::replace(range, text.as_ref()));
                }
                removed => {
                    changes.push(TextChange::insert(position(buffer, start), text.as_ref()));
                    changes.extend(removed.map(TextChange::delete));
                }
            }
            position_after = CursorTarget::FirstNonBlank { line: index };
            continue;
        }
        changes.extend(removed.map(TextChange::delete));
    }

    block_paste_plan(buffer, cursor, changes, position_after)
}

/// Returns the text that a block removes from one row.
///
/// Returns `None` for a row that does not reach the block, or that holds no
/// character inside it.
fn removed_of_row(
    buffer: &TextBuffer,
    line: LineIndex,
    block: ReplacedBlock,
) -> TextRead<Option<CharRange>> {
    if buffer.line_len_chars(line)? < block.left {
        return Ok(None);
    }
    let columns = span::covered_columns(buffer, line, block.left, block.right)?;
    let start = buffer.line_start(line)?.get();
    let range = char_range(buffer, start + columns.start, start + columns.end);
    Ok((range.len_chars() > 0).then_some(range))
}

/// Returns the register value that a count repeats, or `None` when the result
/// passes [`REGISTER_BYTES_MAX`].
pub(crate) fn repeated_within_bound(value: &RegisterValue, times: usize) -> Option<RegisterValue> {
    (value.text().len().saturating_mul(times) <= REGISTER_BYTES_MAX).then(|| value.repeated(times))
}

/// Plans one paste of a block value, one row for each buffer line.
///
/// The rows start at `first_line` and at `column`. `replaced` names the block
/// that the rows replace, for a paste over a Visual block.
///
/// Each row keeps the width of the block: a shorter row gains spaces when text
/// follows it. A line that ends before `column` gains spaces up to the column.
fn plan_block_rows_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    first_line: usize,
    column: usize,
    replaced: Option<ReplacedBlock>,
    value: &RegisterValue,
    times: usize,
) -> TextRead<Option<EditPlan>> {
    let ending = buffer.line_ending().as_str();
    let line_count = buffer.line_count();
    let rows = value.block_lines();
    let width = rows
        .iter()
        .map(|row| row.chars().count())
        .max()
        .unwrap_or(0);
    let selected_rows = replaced.map_or(0, |block| block.last_line - block.first_line + 1);

    let mut changes = Vec::new();
    let mut appended = String::new();
    let mut inserted_bytes = 0_usize;
    for offset in 0..rows.len().max(selected_rows) {
        let index = first_line + offset;
        let line = (index < line_count).then(|| line_at(buffer, index));
        let removed = match line.zip(replaced) {
            Some((line, block)) if offset < selected_rows => removed_of_row(buffer, line, block)?,
            _ => None,
        };
        let Some(row) = rows.get(offset) else {
            changes.extend(removed.map(TextChange::delete));
            continue;
        };

        let (at, padding, text_follows) = match (line, removed) {
            (Some(line), Some(range)) => {
                let end = range.end().get() - buffer.line_start(line)?.get();
                (range.start().get(), 0, end < buffer.line_len_chars(line)?)
            }
            (Some(line), None) => {
                let insert_column = grapheme::boundary_at_or_after(buffer, line, column)?;
                (
                    buffer.line_start(line)?.get() + insert_column,
                    column.saturating_sub(insert_column),
                    insert_column < buffer.line_len_chars(line)?,
                )
            }
            // A line past the end of the buffer starts empty.
            (None, _) => (buffer.len_chars(), column, false),
        };
        let fill = width - row.chars().count();
        // Checked before the text exists, so a wide block over many rows
        // allocates nothing that the bound refuses.
        let bytes = row
            .len()
            .saturating_add(fill)
            .saturating_mul(times)
            .saturating_add(padding)
            .saturating_add(ending.len());
        inserted_bytes = inserted_bytes.saturating_add(bytes);
        if inserted_bytes > REGISTER_BYTES_MAX {
            return Ok(None);
        }

        let mut text = " ".repeat(padding);
        for repeat in 0..times {
            text.push_str(row);
            if text_follows || repeat + 1 < times {
                text.extend(iter::repeat_n(' ', fill));
            }
        }
        match (line, removed) {
            // The last line of the buffer ends with its own terminator, so an
            // appended line starts at the buffer end and carries its terminator
            // behind it.
            (None, _) => {
                appended.push_str(&text);
                appended.push_str(ending);
            }
            (Some(_), Some(range)) => changes.push(TextChange::replace(range, text)),
            (Some(_), None) => changes.push(TextChange::insert(position(buffer, at), text)),
        }
    }
    if !appended.is_empty() {
        changes.push(TextChange::insert(
            position(buffer, buffer.len_chars()),
            appended,
        ));
    }

    let after = CursorTarget::At {
        line: first_line,
        column,
    };
    let Some(mut plan) = block_paste_plan(buffer, cursor, changes, after)? else {
        return Ok(None);
    };
    if replaced.is_none() {
        plan.next_mode = NextMode::Keep;
    }
    Ok(Some(plan))
}

/// Builds the plan of a block paste, or `None` for a refused transaction.
fn block_paste_plan(
    buffer: &TextBuffer,
    cursor: Cursor,
    changes: Vec<TextChange>,
    after: CursorTarget,
) -> TextRead<Option<EditPlan>> {
    let transaction = if changes.is_empty() {
        None
    } else {
        let Ok(transaction) = EditTransaction::new(cursor.position(buffer)?, changes) else {
            return Ok(None);
        };
        Some(transaction)
    };
    Ok(Some(EditPlan {
        transaction,
        value: None,
        cursor: after,
        next_mode: NextMode::Normal,
    }))
}
