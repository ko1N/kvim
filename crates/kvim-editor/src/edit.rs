//! Staged edit plans and the text changes that are not operators.
//!
//! Every function here is pure. It reads the current buffer and returns one
//! [`EditPlan`]. The plan holds the complete transaction, the register value,
//! and the cursor result. [`EditingState`](super::EditingState) commits the plan
//! in one step, so a rejected plan leaves the buffer unchanged.
//!
//! The module builds no plan that changes text outside one
//! [`EditTransaction`], which `docs/text-model.md` requires.

use icu_casemap::{CaseMapper, CaseMapperBorrowed};
use kvim_core::{
    CharPosition, CharRange, EditTransaction, IndentPolicy, LineIndex, ShiftDirection, TextBuffer,
    TextChange,
};
use kvim_input::Command;
use std::iter;

use super::cursor::{ColumnLimit, Cursor};
use super::grapheme;
use super::motion;
use super::operator::OperatorRange;
use super::register::{REGISTER_BYTES_MAX, RegisterShape, RegisterValue};
use super::selection::Selection;
use super::span;
use super::state::BlockRows;

const CASE_MAPPER: CaseMapperBorrowed<'static> = CaseMapper::new();

/// The mode that the editor holds after one plan commits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NextMode {
    /// Keep the current mode, including its selection anchor.
    Keep,
    /// Return to Normal mode.
    Normal,
    /// Enter Insert mode.
    Insert,
}

/// Where the cursor stands after one plan commits.
///
/// The editor resolves the target against the buffer that the transaction
/// produced, so a plan never names a position of the previous buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CursorTarget {
    /// Place the cursor at one line and one column.
    At {
        /// The wanted line.
        line: usize,
        /// The wanted source column.
        column: usize,
    },
    /// Place the cursor at the first non-blank character of one line.
    FirstNonBlank {
        /// The wanted line.
        line: usize,
    },
    /// Place the cursor at one character position of the new buffer.
    Position(usize),
    /// Keep the current line and column, and clamp both again.
    Unchanged,
    /// Place the cursor behind the automatic indent of one new line. The Insert
    /// session removes that indent again when the user does not use it.
    AfterIndent {
        /// The line that holds the indent.
        line: usize,
        /// The width of the indent in characters.
        column: usize,
    },
}

/// One complete, validated change candidate.
#[derive(Clone, Debug)]
pub(super) struct EditPlan {
    /// The transaction, or `None` when the plan changes no text.
    pub(super) transaction: Option<EditTransaction>,
    /// The register value that the plan writes, or `None` to keep the register.
    pub(super) value: Option<RegisterValue>,
    /// The cursor position after the change.
    pub(super) cursor: CursorTarget,
    /// The mode after the change.
    pub(super) next_mode: NextMode,
}

impl EditPlan {
    /// Creates a plan that changes no text and keeps the register.
    pub(super) const fn unchanged() -> Self {
        Self {
            transaction: None,
            value: None,
            cursor: CursorTarget::Unchanged,
            next_mode: NextMode::Keep,
        }
    }
}

/// The automatic indent of one new line.
///
/// A language adapter answers with a level count, and the editor multiplies
/// that count by the shift width, so `EditorSettings` keeps the tab width. kvim
/// uses [`AutoIndent::PreviousLine`] when no adapter serves the buffer, or when
/// the parse result for the current buffer version is not yet available. The
/// editor never waits for a parse result. See `docs/text-model.md`.
///
/// # Examples
///
/// ```
/// use kvim_editor::AutoIndent;
///
/// // The language adapter reports one level inside a block.
/// let inside_block = AutoIndent::Levels(1);
/// assert_eq!(inside_block, AutoIndent::Levels(1));
/// // A buffer without a parse result keeps the previous-line rule.
/// assert_ne!(inside_block, AutoIndent::PreviousLine);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoIndent {
    /// Use the syntax-tree level count of the language adapter.
    Levels(u16),
    /// Copy the indent of the previous non-empty line.
    PreviousLine,
}

/// The side of the cursor line that a new line appears on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OpenDirection {
    /// Open the new line below the cursor line.
    Below,
    /// Open the new line above the cursor line.
    Above,
}

/// The side of the cursor that a paste puts the register text on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PastePlacement {
    /// Paste before the cursor.
    Before,
    /// Paste after the cursor.
    After,
}

/// The direction that a Visual selection moves.
///
/// # Examples
///
/// ```
/// use kvim_editor::MoveDirection;
/// use kvim_input::Command;
///
/// assert_eq!(
///     MoveDirection::of_command(Command::MoveSelectionUp),
///     Some(MoveDirection::Up),
/// );
/// // Every other command moves no selection.
/// assert_eq!(MoveDirection::of_command(Command::MoveDown), None);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoveDirection {
    /// Move the selected lines one line down.
    Down,
    /// Move the selected lines one line up.
    Up,
}

impl MoveDirection {
    /// Returns the direction that one command moves a Visual selection in.
    ///
    /// Returns `None` for every command that moves no selection.
    #[must_use]
    pub const fn of_command(command: Command) -> Option<Self> {
        match command {
            Command::MoveSelectionDown => Some(Self::Down),
            Command::MoveSelectionUp => Some(Self::Up),
            _ => None,
        }
    }
}

/// The block edge that a block insert writes at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BlockEdge {
    /// Insert at the left edge of the rectangle.
    Left,
    /// Insert after the right edge of the rectangle.
    Right,
}

/// Returns the text of complete lines, with the ending of each line.
pub(super) fn lines_text(buffer: &TextBuffer, first: LineIndex, last: LineIndex) -> String {
    buffer.range_text(whole_lines_range(buffer, first, last))
}

/// Returns the range of complete lines, with the ending of each line.
fn whole_lines_range(buffer: &TextBuffer, first: LineIndex, last: LineIndex) -> CharRange {
    let end = if last.get() + 1 < buffer.line_count() {
        buffer.line_start(line_at(buffer, last.get() + 1)).get()
    } else {
        buffer.len_chars()
    };
    char_range(buffer, buffer.line_start(first).get(), end)
}

/// Returns the range that a linewise delete removes.
///
/// The range holds the line ending of the last removed line, so the remaining
/// lines keep their own endings. A delete of every line keeps the last line
/// ending, because the buffer text always ends with one.
pub(super) fn linewise_delete_range(
    buffer: &TextBuffer,
    first: LineIndex,
    last: LineIndex,
) -> CharRange {
    let range = whole_lines_range(buffer, first, last);
    if range.start().get() == 0 && range.end().get() == buffer.len_chars() {
        return line_content_range(buffer, first, last);
    }
    range
}

/// Returns the range that holds the content of complete lines.
///
/// The range stops before the line ending of the last line, so a replacement
/// keeps the line structure around the range.
pub(super) fn line_content_range(
    buffer: &TextBuffer,
    first: LineIndex,
    last: LineIndex,
) -> CharRange {
    char_range(
        buffer,
        buffer.line_start(first).get(),
        line_content_end(buffer, last),
    )
}

/// Returns the first and the last line that one selection covers.
pub(super) fn selection_lines(buffer: &TextBuffer, selection: Selection) -> (LineIndex, LineIndex) {
    match selection {
        Selection::Characterwise(range) => {
            let last = range.end().get().saturating_sub(1).max(range.start().get());
            let last = buffer
                .char_position(last.min(buffer.len_chars()))
                .expect("the clamp keeps the position inside the buffer");
            (
                buffer.char_to_line(range.start()),
                buffer.char_to_line(last),
            )
        }
        Selection::Linewise { first, last } => (first, last),
        Selection::Block {
            first_line,
            last_line,
            ..
        } => (first_line, last_line),
    }
}

/// Returns the line that a moved Visual selection lands behind.
///
/// The moved block takes the automatic indent of a new line at the end of this
/// line, so a caller that holds a parse result reads the syntax indent level
/// there and hands it to the editor. Returns `None` when a buffer limit blocks
/// the move, and when the block lands at the first line of the buffer, where no
/// line precedes it. See `docs/text-model.md`.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_editor::{MoveDirection, Selection, selection_move_indent_line};
/// use kvim_settings::FileSettings;
///
/// let buffer = TextBuffer::from_text("struct Foo {\n}\nfield: u8,\n", kvim_core::BufferBytesMax::default())
///     .expect("the text is small");
/// let line = |index| buffer.line_index(index).expect("the line exists");
/// let one_line = |index| Selection::Linewise {
///     first: line(index),
///     last: line(index),
/// };
///
/// // The field moves up over the closing brace and lands behind `struct Foo {`.
/// assert_eq!(
///     selection_move_indent_line(&buffer, one_line(2), MoveDirection::Up),
///     Some(line(0)),
/// );
/// // The brace moves down over the field and lands behind it.
/// assert_eq!(
///     selection_move_indent_line(&buffer, one_line(1), MoveDirection::Down),
///     Some(line(2)),
/// );
/// // The brace moves up to the first line, where no line precedes it.
/// assert_eq!(
///     selection_move_indent_line(&buffer, one_line(1), MoveDirection::Up),
///     None,
/// );
/// ```
#[must_use]
pub fn selection_move_indent_line(
    buffer: &TextBuffer,
    selection: Selection,
    direction: MoveDirection,
) -> Option<LineIndex> {
    let (first, last) = selection_lines(buffer, selection);
    match direction {
        // The line below the selection swaps over the block, so the block lands
        // behind that line.
        MoveDirection::Down => {
            let below = last.get() + 1;
            (below < buffer.line_count()).then(|| line_at(buffer, below))
        }
        // The block passes the line above it, so it lands behind the line before
        // that one.
        MoveDirection::Up => first
            .get()
            .checked_sub(2)
            .map(|index| line_at(buffer, index)),
    }
}

/// Returns the indent width that the automatic-indent fallback rule produces.
///
/// The rule copies the indent of the previous non-empty line, counted from the
/// given line upward. The syntax-tree rule replaces it whenever a parse result
/// for the current buffer version exists. See `docs/text-model.md`.
pub(super) fn fallback_indent_columns(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    from: LineIndex,
) -> usize {
    for index in (0..=from.get()).rev() {
        let text = buffer.line_text(line_at(buffer, index));
        if !text.trim().is_empty() {
            return indent.measure(&text).columns;
        }
    }
    0
}

/// Returns the indent width of one syntax-tree level count.
///
/// A level count from the language adapter becomes a column count here. The
/// policy already carries the resolved width of one level, so this function
/// holds no indent size of its own. See `docs/settings.md`.
fn level_columns(indent: IndentPolicy, levels: u16) -> usize {
    usize::from(levels).saturating_mul(usize::from(indent.shift_width().get()))
}

/// Returns the indent width of one new line.
fn auto_indent_columns(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    from: LineIndex,
    auto: AutoIndent,
) -> usize {
    match auto {
        AutoIndent::Levels(levels) => level_columns(indent, levels),
        AutoIndent::PreviousLine => fallback_indent_columns(buffer, indent, from),
    }
}

pub(super) fn plan_toggle_case(
    buffer: &TextBuffer,
    cursor: Cursor,
    selection: Option<OperatorRange>,
    count: usize,
) -> EditPlan {
    debug_assert!(count > 0, "the resolver rejects a zero count");
    let cursor_before = cursor.position(buffer);
    match selection {
        Some(OperatorRange::Characterwise(range)) => plan_toggle_range(
            buffer,
            cursor_before,
            range,
            range.start().get(),
            NextMode::Normal,
        ),
        Some(OperatorRange::Linewise { first, last }) => {
            let range = line_content_range(buffer, first, last);
            plan_toggle_range(
                buffer,
                cursor_before,
                range,
                range.start().get(),
                NextMode::Normal,
            )
        }
        Some(OperatorRange::Block {
            first_line,
            last_line,
            left,
            right,
        }) => {
            let range = line_content_range(buffer, first_line, last_line);
            let original = buffer.range_text(range);
            let mut replacement = String::with_capacity(original.len());
            // Each piece keeps the line ending behind its content.
            let pieces = original.split_inclusive('\n');
            for (index, piece) in (first_line.get()..=last_line.get()).zip(pieces) {
                let line = line_at(buffer, index);
                let columns = span::covered_columns(buffer, line, left, right);
                for (column, character) in piece.chars().enumerate() {
                    if columns.contains(&column) {
                        push_toggled_case(&mut replacement, character);
                    } else {
                        replacement.push(character);
                    }
                }
            }
            let transaction = (replacement != original).then(|| {
                EditTransaction::single(cursor_before, TextChange::replace(range, replacement))
            });
            EditPlan {
                transaction,
                value: None,
                cursor: CursorTarget::At {
                    line: first_line.get(),
                    column: left,
                },
                next_mode: NextMode::Normal,
            }
        }
        None => {
            let line = cursor.line();
            let start = cursor_before.get();
            let line_end = line_content_end(buffer, line);
            let column = grapheme::column_right(buffer, line, cursor.column().get(), count);
            let end = (buffer.line_start(line).get() + column).min(line_end);
            let range = char_range(buffer, start, end);
            let cursor_after = if end == line_end {
                end.saturating_sub(1).max(start)
            } else {
                end
            };
            plan_toggle_range(buffer, cursor_before, range, cursor_after, NextMode::Keep)
        }
    }
}

fn plan_toggle_range(
    buffer: &TextBuffer,
    cursor_before: CharPosition,
    range: CharRange,
    cursor_after: usize,
    next_mode: NextMode,
) -> EditPlan {
    let original = buffer.range_text(range);
    let replacement = toggled_case(&original);
    let transaction = (replacement != original)
        .then(|| EditTransaction::single(cursor_before, TextChange::replace(range, replacement)));
    EditPlan {
        transaction,
        value: None,
        cursor: CursorTarget::Position(cursor_after),
        next_mode,
    }
}

fn toggled_case(text: &str) -> String {
    let mut toggled = String::with_capacity(text.len());
    for character in text.chars() {
        push_toggled_case(&mut toggled, character);
    }
    toggled
}

fn push_toggled_case(toggled: &mut String, character: char) {
    let toggled_character = match character {
        // Neovim maps sharp s to its one-character uppercase form.
        'ß' => 'ẞ',
        _ if character.is_lowercase() => CASE_MAPPER.simple_uppercase(character),
        _ if character.is_uppercase() => CASE_MAPPER.simple_lowercase(character),
        _ => character,
    };
    toggled.push(toggled_character);
}

/// Plans one new line above or below the cursor line.
///
/// The new line and its automatic indent are one transaction, so one undo
/// reverses both.
pub(super) fn plan_open_line(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    direction: OpenDirection,
    auto: AutoIndent,
) -> EditPlan {
    let line = cursor.line();
    let ending = buffer.line_ending().as_str();
    let rendered = indent.render(auto_indent_columns(buffer, indent, line, auto));
    let column = rendered.chars().count();
    // The new line goes in front of a line start, so no existing line changes
    // its ending.
    let new_line = match direction {
        OpenDirection::Below => line.get() + 1,
        OpenDirection::Above => line.get(),
    };
    let at = whole_lines_range(buffer, line, line);
    let at = match direction {
        OpenDirection::Below => at.end(),
        OpenDirection::Above => at.start(),
    }
    .get();
    let text = format!("{rendered}{ending}");
    let at = position(buffer, at);
    EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer),
            TextChange::insert(at, text),
        )),
        value: None,
        cursor: CursorTarget::AfterIndent {
            line: new_line,
            column,
        },
        next_mode: NextMode::Insert,
    }
}

/// Plans one line break at the cursor, with the automatic indent.
///
/// The plan uses the same automatic indent as `o` and `O`, so `Enter` receives
/// the same result. The line break and its indent are one transaction, so one
/// undo reverses both. See `docs/text-model.md`.
///
/// The text after the cursor moves to the new line, behind the indent.
pub(super) fn plan_line_break(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    auto: AutoIndent,
) -> EditPlan {
    let at = cursor.position(buffer);
    let rendered = indent.render(auto_indent_columns(buffer, indent, cursor.line(), auto));
    let text = format!("{}{rendered}", buffer.line_ending().as_str());
    EditPlan {
        transaction: Some(EditTransaction::single(at, TextChange::insert(at, text))),
        value: None,
        cursor: CursorTarget::AfterIndent {
            line: cursor.line().get() + 1,
            column: rendered.chars().count(),
        },
        next_mode: NextMode::Keep,
    }
}

/// Plans one delete of the character before the cursor.
///
/// At column zero the plan removes the line ending before the cursor line, so
/// the two lines join. At the start of the buffer the plan changes nothing. The
/// plan writes no register value, because a backward delete does not fill a
/// register in Vim.
pub(super) fn plan_delete_backward(buffer: &TextBuffer, cursor: Cursor) -> EditPlan {
    let at = cursor.position(buffer);
    let line = cursor.line();
    let range = if cursor.column().get() > 0 {
        // The delete takes one grapheme cluster, so a combining mark leaves the
        // buffer together with the letter that carries it.
        let start = grapheme::column_left(buffer, line, cursor.column().get(), 1);
        let start = buffer.column_to_char(
            line,
            buffer
                .source_column(line, start)
                .expect("a cluster boundary of the line is a column of the line"),
        );
        char_range(buffer, start.get(), at.get())
    } else if line.get() > 0 {
        // The line ending is two characters in a CRLF buffer, so the range
        // starts at the content end of the previous line instead of one
        // character back.
        let previous = line_at(buffer, line.get() - 1);
        char_range(buffer, line_content_end(buffer, previous), at.get())
    } else {
        return EditPlan::unchanged();
    };
    EditPlan {
        transaction: Some(EditTransaction::single(at, TextChange::delete(range))),
        value: None,
        cursor: CursorTarget::Position(range.start().get()),
        next_mode: NextMode::Keep,
    }
}

/// Plans one delete of the characters between two positions, which keeps the
/// cursor on its line and column.
pub(super) fn plan_delete_range(
    buffer: &TextBuffer,
    cursor: Cursor,
    start: usize,
    end: usize,
) -> EditPlan {
    let range = char_range(buffer, start, end);
    EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer),
            TextChange::delete(range),
        )),
        ..EditPlan::unchanged()
    }
}

/// Plans one delete of the word before the cursor.
///
/// The range reaches from the cursor back to the previous word start, which
/// [`motion::move_previous_word_start`] selects. `Ctrl-W` and `b` therefore
/// agree on where a word starts, and the range also removes the blanks between
/// the cursor and that word, because `b` walks over them.
///
/// The range crosses a line boundary when the previous word start stands on an
/// earlier line, exactly as `b` does. At the start of the buffer the plan
/// changes nothing. The plan writes no register value, because a backward
/// delete does not fill a register in Vim.
pub(super) fn plan_delete_word_backward(
    buffer: &TextBuffer,
    limit: ColumnLimit,
    cursor: Cursor,
) -> EditPlan {
    let at = cursor.position(buffer);
    if at.get() == 0 {
        return EditPlan::unchanged();
    }
    let start = motion::move_previous_word_start(buffer, cursor, limit, 1).position(buffer);
    debug_assert!(
        start.get() < at.get(),
        "the walk starts one position back, so a cursor past the buffer start always moves"
    );
    let range = char_range(buffer, start.get(), at.get());
    EditPlan {
        transaction: Some(EditTransaction::single(at, TextChange::delete(range))),
        value: None,
        cursor: CursorTarget::Position(range.start().get()),
        next_mode: NextMode::Keep,
    }
}

/// Plans one insertion of typed text at the cursor.
///
/// Each `\n` of `text` becomes the line ending of `buffer` before the plan
/// builds the transaction, so a paste into a CRLF buffer inserts `\r\n`
/// instead of a bare line feed. See `docs/text-model.md`.
pub(super) fn plan_insert_text(buffer: &TextBuffer, cursor: Cursor, text: &str) -> EditPlan {
    let at = cursor.position(buffer);
    let text = buffer.line_ending().ending_lines(text);
    let end = at.get() + text.chars().count();
    EditPlan {
        transaction: Some(EditTransaction::single(
            at,
            TextChange::insert(at, text.into_owned()),
        )),
        value: None,
        cursor: CursorTarget::Position(end),
        next_mode: NextMode::Keep,
    }
}

/// Plans the text of a block insert for every row below the first one.
///
/// `offset` is the distance of the insert column from the block edge of the
/// first row. `I` skips a row that ends before the block, and `A` pads it with
/// blanks. The result is `None` when the rows pass the buffer byte limit or the
/// transaction bound, so the caller never writes a part of the block.
pub(super) fn plan_block_rows(
    buffer: &TextBuffer,
    cursor: Cursor,
    block: BlockRows,
    offset: usize,
    text: &str,
) -> Option<EditPlan> {
    let text = buffer.line_ending().ending_lines(text);
    let mut changes = Vec::new();
    // The bound stops the plan before it allocates text that no buffer holds.
    let mut bytes = buffer.logical_len_bytes() as u64;
    for index in block.first_line + 1..=block.last_line.min(buffer.line_count() - 1) {
        let line = line_at(buffer, index);
        let len_chars = buffer.line_len_chars(line);
        let columns = span::covered_columns(buffer, line, block.left, block.right);
        let (column, padding) = match block.edge {
            BlockEdge::Left if len_chars < block.left => continue,
            BlockEdge::Left => ((columns.start + offset).min(len_chars), 0),
            BlockEdge::Right if block.right == usize::MAX => (len_chars, 0),
            BlockEdge::Right => {
                let wanted = columns.end.max(block.right + 1) + offset;
                (wanted.min(len_chars), wanted.saturating_sub(len_chars))
            }
        };
        bytes = bytes.saturating_add((padding + text.len()) as u64);
        if bytes > buffer.bytes_max().get() {
            return None;
        }
        let at = position(buffer, buffer.line_start(line).get() + column);
        let mut inserted = " ".repeat(padding);
        inserted.push_str(&text);
        changes.push(TextChange::insert(at, inserted));
    }
    if changes.is_empty() {
        return Some(EditPlan::unchanged());
    }
    let transaction = EditTransaction::new(cursor.position(buffer), changes).ok()?;
    Some(EditPlan {
        transaction: Some(transaction),
        ..EditPlan::unchanged()
    })
}

/// Plans one line-comment toggle over complete lines.
///
/// The plan removes the token when every affected non-blank line already starts
/// with it, and adds the token otherwise. The token goes behind the existing
/// indent of each line, so the indent survives the toggle. A blank line
/// receives no change. The complete toggle is one transaction, so one undo
/// reverses it. See `docs/language-services.md`.
pub(super) fn plan_toggle_comment(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    first: LineIndex,
    last: LineIndex,
    token: &str,
) -> EditPlan {
    let lines: Vec<(LineIndex, String)> = (first.get()..=last.get())
        .map(|index| {
            let line = line_at(buffer, index);
            (line, buffer.line_text(line))
        })
        .filter(|(_, text)| !text.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return EditPlan::unchanged();
    }
    let remove = lines
        .iter()
        .all(|(_, text)| text.trim_start().starts_with(token));

    let mut changes = Vec::with_capacity(lines.len());
    for (line, text) in &lines {
        let start = buffer.line_start(*line).get() + indent.measure(text).char_len;
        let change = if remove {
            // The toggle also removes the one separating space that it wrote.
            let rest: String = text
                .trim_start()
                .chars()
                .skip(token.chars().count())
                .collect();
            let removed = token.chars().count() + usize::from(rest.starts_with(' '));
            TextChange::delete(char_range(buffer, start, start + removed))
        } else {
            TextChange::insert(position(buffer, start), format!("{token} "))
        };
        changes.push(change);
    }

    let Ok(transaction) = EditTransaction::new(cursor.position(buffer), changes) else {
        return EditPlan::unchanged();
    };
    EditPlan {
        transaction: Some(transaction),
        value: None,
        cursor: CursorTarget::Unchanged,
        next_mode: NextMode::Normal,
    }
}

/// Plans one shift of every selected line by one shift width.
///
/// An empty line keeps its shape, like Vim. The plan keeps the current mode, so
/// the Visual selection survives the change.
pub(super) fn plan_shift_lines(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    first: LineIndex,
    last: LineIndex,
    direction: ShiftDirection,
) -> EditPlan {
    let mut changes = Vec::new();
    for index in first.get()..=last.get() {
        let line = line_at(buffer, index);
        let text = buffer.line_text(line);
        if text.is_empty() {
            continue;
        }
        let measured = indent.measure(&text);
        let rendered = indent.render(indent.shift_columns(measured.columns, direction));
        let existing: String = text.chars().take(measured.char_len).collect();
        if rendered == existing {
            continue;
        }
        let start = buffer.line_start(line).get();
        let range = char_range(buffer, start, start + measured.char_len);
        changes.push(TextChange::replace(range, rendered));
    }

    let Ok(transaction) = EditTransaction::new(cursor.position(buffer), changes) else {
        return EditPlan::unchanged();
    };
    EditPlan {
        transaction: Some(transaction),
        value: None,
        cursor: CursorTarget::Unchanged,
        next_mode: NextMode::Keep,
    }
}

/// Plans one move of the selected lines by one line, with a reindent.
///
/// The moved lines keep their relative indent, and an empty line inside the
/// block stays empty. The first moved line takes the automatic indent of its
/// new position, so a block that moves into a scope gains one level and a block
/// that moves out of one loses a level. Returns `None` at the buffer limits,
/// where no move is possible.
pub(super) fn plan_move_lines(
    buffer: &TextBuffer,
    indent: IndentPolicy,
    cursor: Cursor,
    first: LineIndex,
    last: LineIndex,
    direction: MoveDirection,
    auto: AutoIndent,
) -> Option<EditPlan> {
    let (region_first, region_last, block_offset, cursor_line) = match direction {
        MoveDirection::Down => {
            if last.get() + 1 >= buffer.line_count() {
                return None;
            }
            (first.get(), last.get() + 1, 1, cursor.line().get() + 1)
        }
        MoveDirection::Up => {
            if first.get() == 0 {
                return None;
            }
            (
                first.get() - 1,
                last.get(),
                0,
                cursor.line().get().saturating_sub(1),
            )
        }
    };

    // Each line moves with its own ending.
    let mut lines = Vec::new();
    let mut endings = Vec::new();
    for index in region_first..=region_last {
        let line = line_at(buffer, index);
        let content = buffer.line_text(line);
        let whole = buffer.range_text(whole_lines_range(buffer, line, line));
        endings.push(whole[content.len()..].to_owned());
        lines.push(content);
    }
    match direction {
        MoveDirection::Down => {
            lines.rotate_right(1);
            endings.rotate_right(1);
        }
        MoveDirection::Up => {
            lines.rotate_left(1);
            endings.rotate_left(1);
        }
    }
    reindent_block(indent, buffer, &mut lines, region_first, block_offset, auto);

    let range = whole_lines_range(
        buffer,
        line_at(buffer, region_first),
        line_at(buffer, region_last),
    );
    let replacement: String = lines
        .into_iter()
        .zip(endings)
        .flat_map(|(content, ending)| [content, ending])
        .collect();
    Some(EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer),
            TextChange::replace(range, replacement),
        )),
        value: None,
        cursor: CursorTarget::At {
            line: cursor_line,
            column: cursor.column().get(),
        },
        next_mode: NextMode::Keep,
    })
}

/// Plans one paste of a register value beside the cursor, `times` times.
///
/// Returns `None` when the result passes an editor limit.
pub(super) fn plan_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
    times: usize,
) -> Option<EditPlan> {
    if value.is_empty() {
        return Some(EditPlan::unchanged());
    }
    if value.shape() == RegisterShape::Blockwise {
        let column = paste_column(buffer, cursor, placement);
        let first_line = cursor.line().get();
        return plan_block_rows_paste(buffer, cursor, first_line, column, None, value, times);
    }
    let value = repeated_within_bound(value, times)?;
    Some(if value.shape() == RegisterShape::Linewise {
        plan_linewise_paste(buffer, cursor, &value, placement)
    } else {
        plan_characterwise_paste(buffer, cursor, &value, placement)
    })
}

/// Plans one paste that replaces a Visual selection.
///
/// The plan writes no register value, so the source register survives the
/// replacement. `docs/input-actions.md` requires that rule. A block selection
/// takes [`plan_block_paste`].
pub(super) fn plan_visual_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    selection: Selection,
    value: &RegisterValue,
) -> EditPlan {
    let ending = buffer.line_ending().as_str();
    let pasted = buffer.line_ending().ending_lines(value.text());
    let pasted: &str = &pasted;
    match selection {
        Selection::Linewise { first, last } => {
            let text = match value.shape() {
                RegisterShape::Linewise => pasted.strip_suffix(ending).unwrap_or(pasted).to_owned(),
                RegisterShape::Characterwise | RegisterShape::Blockwise => pasted.to_owned(),
            };
            let range = line_content_range(buffer, first, last);
            EditPlan {
                transaction: Some(EditTransaction::single(
                    cursor.position(buffer),
                    TextChange::replace(range, text),
                )),
                value: None,
                cursor: CursorTarget::FirstNonBlank { line: first.get() },
                next_mode: NextMode::Normal,
            }
        }
        Selection::Characterwise(selected) => {
            let range = span::keeping_final_line_break(buffer, selected);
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
                    cursor.position(buffer),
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
    }
}

/// Returns the column where a paste beside the cursor inserts.
fn paste_column(buffer: &TextBuffer, cursor: Cursor, placement: PastePlacement) -> usize {
    let column = cursor.column().get();
    match placement {
        PastePlacement::Before => column,
        PastePlacement::After => grapheme::boundary_at_or_after(buffer, cursor.line(), column + 1),
    }
}

fn plan_characterwise_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
) -> EditPlan {
    let line = cursor.line();
    let column = paste_column(buffer, cursor, placement);
    let at = position(buffer, buffer.line_start(line).get() + column);
    let text = buffer.line_ending().ending_lines(value.text());
    let end = at.get() + text.chars().count();
    EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer),
            TextChange::insert(at, text),
        )),
        value: None,
        cursor: CursorTarget::Position(end.saturating_sub(1)),
        next_mode: NextMode::Keep,
    }
}

fn plan_linewise_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    value: &RegisterValue,
    placement: PastePlacement,
) -> EditPlan {
    let line = cursor.line();
    let around = whole_lines_range(buffer, line, line);
    let (at, first_line) = match placement {
        PastePlacement::Before => (around.start(), line.get()),
        PastePlacement::After => (around.end(), line.get() + 1),
    };
    let at = at.get();
    let text = buffer.line_ending().ending_lines(value.text()).into_owned();
    let at = position(buffer, at);
    EditPlan {
        transaction: Some(EditTransaction::single(
            cursor.position(buffer),
            TextChange::insert(at, text),
        )),
        value: None,
        cursor: CursorTarget::FirstNonBlank { line: first_line },
        next_mode: NextMode::Keep,
    }
}

/// The rows of a Visual block that a paste replaces.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplacedBlock {
    /// The first selected line.
    pub(super) first_line: usize,
    /// The last selected line.
    pub(super) last_line: usize,
    /// The left column of the block.
    pub(super) left: usize,
    /// The right column of the block, or [`usize::MAX`] after `$`.
    pub(super) right: usize,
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
pub(super) fn plan_block_paste(
    buffer: &TextBuffer,
    cursor: Cursor,
    block: ReplacedBlock,
    value: &RegisterValue,
    times: usize,
) -> Option<EditPlan> {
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

    let value = repeated_within_bound(value, times)?;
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
        let removed = removed_of_row(buffer, line, block);
        let first = index == block.first_line;
        // A short row receives no text. A value of several lines and a linewise
        // value go into the text once.
        let insert =
            !linewise && buffer.line_len_chars(line) >= block.left && (first || !several_lines);
        if insert {
            inserted_bytes = inserted_bytes.checked_add(text.len())?;
            if inserted_bytes > REGISTER_BYTES_MAX {
                return None;
            }
            let range = removed.unwrap_or_else(|| {
                let at = buffer.line_start(line).get() + block.left;
                char_range(buffer, at, at)
            });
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
            let start = buffer.line_start(line).get();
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
fn removed_of_row(buffer: &TextBuffer, line: LineIndex, block: ReplacedBlock) -> Option<CharRange> {
    if buffer.line_len_chars(line) < block.left {
        return None;
    }
    let columns = span::covered_columns(buffer, line, block.left, block.right);
    let start = buffer.line_start(line).get();
    let range = char_range(buffer, start + columns.start, start + columns.end);
    (range.len_chars() > 0).then_some(range)
}

/// Returns the register value that a count repeats, or `None` when the result
/// passes [`REGISTER_BYTES_MAX`].
pub(super) fn repeated_within_bound(value: &RegisterValue, times: usize) -> Option<RegisterValue> {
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
) -> Option<EditPlan> {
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
        let removed = line.zip(replaced).and_then(|(line, block)| {
            (offset < selected_rows)
                .then(|| removed_of_row(buffer, line, block))
                .flatten()
        });
        let Some(row) = rows.get(offset) else {
            changes.extend(removed.map(TextChange::delete));
            continue;
        };

        let (at, padding, text_follows) = match (line, removed) {
            (Some(line), Some(range)) => {
                let end = range.end().get() - buffer.line_start(line).get();
                (range.start().get(), 0, end < buffer.line_len_chars(line))
            }
            (Some(line), None) => {
                let insert_column = grapheme::boundary_at_or_after(buffer, line, column);
                (
                    buffer.line_start(line).get() + insert_column,
                    column.saturating_sub(insert_column),
                    insert_column < buffer.line_len_chars(line),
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
            .checked_add(fill)?
            .checked_mul(times)?
            .checked_add(padding)?
            .checked_add(ending.len())?;
        inserted_bytes = inserted_bytes.checked_add(bytes)?;
        if inserted_bytes > REGISTER_BYTES_MAX {
            return None;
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
    let mut plan = block_paste_plan(buffer, cursor, changes, after)?;
    if replaced.is_none() {
        plan.next_mode = NextMode::Keep;
    }
    Some(plan)
}

/// Builds the plan of a block paste, or `None` for a refused transaction.
fn block_paste_plan(
    buffer: &TextBuffer,
    cursor: Cursor,
    changes: Vec<TextChange>,
    after: CursorTarget,
) -> Option<EditPlan> {
    let transaction = if changes.is_empty() {
        None
    } else {
        Some(EditTransaction::new(cursor.position(buffer), changes).ok()?)
    };
    Some(EditPlan {
        transaction,
        value: None,
        cursor: after,
        next_mode: NextMode::Normal,
    })
}

/// Aligns the moved block with its new scope and keeps its shape.
///
/// The syntax rule of the language adapter answers first, so the block gains one
/// level when it moves into a scope and loses one level when it leaves one.
/// Without a parse result the previous-line rule answers instead: the block
/// copies the indent of the nearest non-empty line above its new position.
fn reindent_block(
    indent: IndentPolicy,
    buffer: &TextBuffer,
    lines: &mut [String],
    region_first: usize,
    block_offset: usize,
    auto: AutoIndent,
) {
    // Exactly one line swaps over the block, so the block is one line shorter
    // than the window that the plan rewrites. The swapped line keeps its own
    // indent, because it stays in its scope.
    let block_end = block_offset + lines.len().saturating_sub(1);
    let Some(block_first) = lines.get(block_offset) else {
        return;
    };
    if block_first.trim().is_empty() {
        return;
    }
    let current = indent.measure(block_first).columns as isize;

    let target = match auto {
        AutoIndent::Levels(levels) => level_columns(indent, levels),
        AutoIndent::PreviousLine => {
            // The line that swaps over the block, when the block moves down.
            let above = lines[..block_offset]
                .iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| indent.measure(line).columns);
            match (above, region_first) {
                (Some(columns), _) => columns,
                (None, 0) => 0,
                (None, _) => {
                    fallback_indent_columns(buffer, indent, line_at(buffer, region_first - 1))
                }
            }
        }
    };

    let delta = target as isize - current;
    for line in &mut lines[block_offset..block_end] {
        if line.trim().is_empty() {
            continue;
        }
        let measured = indent.measure(line);
        let columns = (measured.columns as isize + delta).max(0) as usize;
        let rest: String = line.chars().skip(measured.char_len).collect();
        *line = format!("{}{rest}", indent.render(columns));
    }
}

fn line_at(buffer: &TextBuffer, index: usize) -> LineIndex {
    buffer
        .line_index(index.min(buffer.line_count() - 1))
        .expect("the clamp keeps the line index inside the buffer")
}

fn line_content_end(buffer: &TextBuffer, line: LineIndex) -> usize {
    span::content_end(buffer, line).get()
}

fn position(buffer: &TextBuffer, at: usize) -> CharPosition {
    buffer
        .char_position(at.min(buffer.len_chars()))
        .expect("the clamp keeps the position inside the buffer")
}

fn char_range(buffer: &TextBuffer, start: usize, end: usize) -> CharRange {
    let start = position(buffer, start);
    let end = position(buffer, end.max(start.get()));
    CharRange::new(start, end).expect("the clamp keeps the start before the end")
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
