//! The mode of the editor and the selection that the mode owns.
//!
//! The selection shape follows the mode. [`ModeState`] carries the anchor inside
//! the mode variant, so a rectangular selection in Normal mode, or a
//! characterwise anchor in Visual Block mode, cannot be built.

use kvim_core::{CharPosition, CharRange, LineIndex, SourceColumn, TextBuffer, TextRead};
use kvim_input::Mode;

use super::cursor::{ColumnLimit, Cursor};
use super::span::{self, LineBreak};

/// The point where one Visual selection started.
///
/// The point keeps a line and a column, because a rectangular selection needs
/// both. The column belongs to the anchor line, and a shorter line inside a
/// rectangle receives no change. Every Visual mode derives its own anchor from
/// this point, so one window keeps one anchor across a mode change. See
/// `docs/input-actions.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnchorPoint {
    /// The line of the anchor.
    pub line: LineIndex,
    /// The source column of the anchor.
    pub column: SourceColumn,
}

/// The active mode and its selection anchor.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_editor::{ColumnLimit, ModeState};
/// use kvim_input::Mode;
/// use kvim_settings::FileSettings;
///
/// let buffer = TextBuffer::from_text("alpha\n", kvim_core::BufferBytesMax::default())
///     .expect("the text is small");
/// let start = buffer.char_position(0).expect("the position exists");
///
/// assert_eq!(ModeState::Normal.mode(), Mode::Normal);
/// assert_eq!(ModeState::Normal.column_limit(), ColumnLimit::LastCharacter);
/// assert_eq!(ModeState::Insert.column_limit(), ColumnLimit::AfterLastCharacter);
/// assert_eq!(ModeState::Visual { anchor: start }.mode(), Mode::Visual);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ModeState {
    /// Motions, operators, and commands act on the buffer.
    #[default]
    Normal,
    /// Printable keys insert text through edit transactions.
    Insert,
    /// A characterwise selection follows the cursor.
    Visual {
        /// The character position where the selection started.
        anchor: CharPosition,
    },
    /// A linewise selection follows the cursor.
    VisualLine {
        /// The line where the selection started.
        anchor: LineIndex,
    },
    /// A rectangular selection follows the cursor.
    VisualBlock {
        /// The corner where the selection started.
        anchor: AnchorPoint,
    },
}

impl ModeState {
    /// Joins one editor mode with the anchor point of one window.
    ///
    /// The mode is global and the anchor belongs to the window, so this
    /// function builds the pair that a selection needs. Each Visual mode
    /// derives its own anchor shape from the point. Normal mode and Insert mode
    /// hold no anchor and ignore it.
    ///
    /// The caller passes an anchor that it already clamped to the buffer, so
    /// the point always names a column of its own line.
    pub fn of(mode: Mode, buffer: &TextBuffer, anchor: AnchorPoint) -> TextRead<Self> {
        Ok(match mode {
            Mode::Normal => Self::Normal,
            Mode::Insert => Self::Insert,
            Mode::Visual => Self::Visual {
                anchor: buffer.column_to_char(anchor.line, anchor.column)?,
            },
            Mode::VisualLine => Self::VisualLine {
                anchor: anchor.line,
            },
            Mode::VisualBlock => Self::VisualBlock { anchor },
        })
    }

    /// Returns the mode that the state holds.
    #[must_use]
    pub const fn mode(self) -> Mode {
        match self {
            Self::Normal => Mode::Normal,
            Self::Insert => Mode::Insert,
            Self::Visual { .. } => Mode::Visual,
            Self::VisualLine { .. } => Mode::VisualLine,
            Self::VisualBlock { .. } => Mode::VisualBlock,
        }
    }

    /// Returns the last column that the cursor may hold in this mode.
    #[must_use]
    pub const fn column_limit(self) -> ColumnLimit {
        match self {
            Self::Insert => ColumnLimit::AfterLastCharacter,
            Self::Normal
            | Self::Visual { .. }
            | Self::VisualLine { .. }
            | Self::VisualBlock { .. } => ColumnLimit::LastCharacter,
        }
    }

    /// Returns the selection between the anchor and the cursor.
    ///
    /// Returns `None` in Normal mode and in Insert mode, because neither mode
    /// holds an anchor.
    pub fn selection(self, buffer: &TextBuffer, cursor: Cursor) -> TextRead<Option<Selection>> {
        Ok(match self {
            Self::Normal | Self::Insert => None,
            Self::Visual { anchor } => {
                let head = cursor.position(buffer)?;
                let first = anchor.min(head);
                let last = anchor.max(head);
                // The Visual selection is inclusive, so the range ends after the
                // last selected cluster, or after the break of an empty line.
                let end = span::inclusive_end(buffer, last, LineBreak::Taken)?;
                let range = CharRange::new(first, end)
                    .expect("the smaller position never follows the larger position");
                Some(Selection::Characterwise(range))
            }
            Self::VisualLine { anchor } => {
                let head = cursor.line();
                Some(Selection::Linewise {
                    first: anchor.min(head),
                    last: anchor.max(head),
                })
            }
            Self::VisualBlock { anchor } => {
                let head_line = cursor.line();
                let head_column = cursor.column();
                Some(Selection::Block {
                    first_line: anchor.line.min(head_line),
                    last_line: anchor.line.max(head_line),
                    left: anchor.column.min(head_column),
                    right: anchor.column.max(head_column),
                })
            }
        })
    }
}

/// The text that the active Visual mode selects.
///
/// The operators build their edit transactions from these values. The mode
/// state produces them only.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_editor::{ColumnLimit, Cursor, ModeState, Selection};
/// use kvim_settings::FileSettings;
///
/// let buffer = TextBuffer::from_text("alpha\nbeta\n", kvim_core::BufferBytesMax::default())
///     .expect("the text is small");
/// let anchor = buffer.line_index(0).expect("the first line exists");
/// let cursor = Cursor::clamped(&buffer, 1, 0, ColumnLimit::LastCharacter).unwrap();
///
/// let selection = ModeState::VisualLine { anchor }
///     .selection(&buffer, cursor).unwrap()
///     .expect("a Visual mode always holds a selection");
/// assert!(matches!(selection, Selection::Linewise { .. }));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection {
    /// A run of characters, from the first selected character to the position
    /// after the last selected character. On an empty line that character is
    /// the line break, also the final one, which no operator removes.
    Characterwise(CharRange),
    /// Complete lines, from the first line to the last line.
    Linewise {
        /// The first selected line.
        first: LineIndex,
        /// The last selected line.
        last: LineIndex,
    },
    /// A rectangle of columns over a run of lines.
    ///
    /// The columns are the block edges. A line that is shorter than the left
    /// edge receives no change.
    Block {
        /// The first selected line.
        first_line: LineIndex,
        /// The last selected line.
        last_line: LineIndex,
        /// The left edge of the rectangle.
        left: SourceColumn,
        /// The right edge of the rectangle.
        right: SourceColumn,
    },
}
