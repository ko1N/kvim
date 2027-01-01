//! The view of one window into one buffer.
//!
//! A window owns its cursor, its selection anchor, and its viewport. Two windows
//! that show one buffer therefore move and scroll independently: they share the
//! text and nothing else. The mode is global, as it is in Vim, so
//! [`EditingState`](super::EditingState) keeps it. See `docs/windows.md`.

use std::num::NonZeroU16;
use std::slice;

use kvim_core::{LineIndex, LineSplice, TextBuffer, TextRead};
use kvim_settings::DisplaySettings;

use super::cursor::{ColumnLimit, Cursor};
use super::selection::AnchorPoint;
use super::viewport::Viewport;

/// The cursor, the selection anchor, and the viewport of one window.
///
/// The value is pure. It holds no buffer text, so the window tree stores it
/// beside the buffer identity of the window.
///
/// # Examples
///
/// ```
/// use std::num::NonZeroU16;
///
/// use kvim_core::TextBuffer;
/// use kvim_editor::{EditContext, EditingState, Registers, Viewport, WindowState};
/// use kvim_input::Command;
/// use kvim_settings::{EditorSettings, FileSettings};
///
/// let text = "line\n".repeat(100);
/// let mut buffer = TextBuffer::from_text(&text);
/// let settings = EditorSettings::default();
/// let mut registers = Registers::default();
/// let mut context = EditContext {
///     buffer: &mut buffer,
///     settings: &settings,
///     search: None,
///     language_indent_width: None,
///     registers: &mut registers,
/// };
///
/// let rows = NonZeroU16::new(10).expect("the literal 10 is not zero");
/// let cells = NonZeroU16::new(80).expect("the literal 80 is not zero");
/// let viewport = Viewport::new(rows, cells);
///
/// // Two windows show one buffer. Both start at the first line.
/// let left = WindowState::new(viewport);
/// let mut right = WindowState::new(viewport);
/// let mut editing = EditingState::new();
///
/// // A move in the right window scrolls the right window alone.
/// editing.apply(&mut context, &mut right, Command::MoveLastLine, None).unwrap();
/// assert!(right.first_line() > 0);
/// assert_eq!(left.first_line(), 0);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowState {
    pub(super) cursor: Cursor,
    /// The point where the Visual selection of this window started.
    ///
    /// The value is `Some` exactly while a Visual mode is active, because every
    /// mode transition writes the mode and the anchor together.
    pub(super) anchor: Option<AnchorPoint>,
    pub(super) viewport: Viewport,
}

impl WindowState {
    /// Creates the state of a window that shows the start of a buffer.
    ///
    /// The value needs no buffer, because [`Cursor::ORIGIN`] is valid for every
    /// buffer.
    #[must_use]
    pub const fn new(viewport: Viewport) -> Self {
        Self {
            cursor: Cursor::ORIGIN,
            anchor: None,
            viewport,
        }
    }

    /// Returns the cursor of the window.
    #[must_use]
    pub const fn cursor(self) -> Cursor {
        self.cursor
    }

    /// Returns the viewport of the window.
    #[must_use]
    pub const fn viewport(self) -> Viewport {
        self.viewport
    }

    /// Returns the first visible line of the window.
    #[must_use]
    pub const fn first_line(self) -> usize {
        self.viewport.first_line()
    }

    /// Returns the first visible source column of the window.
    #[must_use]
    pub const fn left_column(self) -> usize {
        self.viewport.left_column()
    }

    /// Returns the viewport with a new first visible source column.
    ///
    /// A terminal renderer uses this after it maps source columns to terminal
    /// cells. The column must not follow the cursor column.
    #[must_use]
    pub fn with_left_column(self, left_column: usize) -> Self {
        debug_assert!(
            left_column <= self.cursor.column().get(),
            "a reconciled viewport starts at or before its cursor"
        );
        Self {
            viewport: self.viewport.with_left_column(left_column),
            ..self
        }
    }

    /// Returns the state of a window that starts to show another buffer.
    ///
    /// The cursor, the anchor, and both scroll offsets belong to the previous
    /// text, so they restart. The window size stays, because the layout did not
    /// change.
    #[must_use]
    pub const fn showing_new_buffer(self) -> Self {
        Self {
            cursor: Cursor::ORIGIN,
            anchor: None,
            viewport: self.viewport.with_first_line(0).with_left_column(0),
        }
    }

    /// Returns the state at a new window size and keeps both scroll offsets.
    #[must_use]
    pub const fn resized(self, height_rows: NonZeroU16, width_cells: NonZeroU16) -> Self {
        Self {
            viewport: self.viewport.resized(height_rows, width_cells),
            ..self
        }
    }

    /// Returns the state with its positions at or in front of the line `last`.
    ///
    /// It reads no text. A text that replaced another one can be shorter, and
    /// its lines can lie on pages that are not resident yet. A cursor behind
    /// `last` then moves to the start of `last`, and its selection ends.
    #[must_use]
    pub fn clamped_to_line(self, last: LineIndex) -> Self {
        if self.cursor.line() <= last {
            let first_line = self.viewport.first_line().min(last.get());
            return Self {
                anchor: self.anchor.filter(|anchor| anchor.line <= last),
                viewport: self.viewport.with_first_line(first_line),
                ..self
            };
        }
        let first_line = self.viewport.first_line().min(last.get());
        Self {
            cursor: Cursor::at_line_start(last),
            anchor: None,
            viewport: self
                .viewport
                .with_first_line(first_line)
                .with_left_column(0),
        }
    }

    /// Returns the start of the Visual selection, while the window holds one.
    #[must_use]
    pub const fn anchor(self) -> Option<AnchorPoint> {
        self.anchor
    }

    /// Returns the state with its selection anchor inside the current text.
    pub fn with_anchor_inside(self, buffer: &TextBuffer) -> TextRead<Self> {
        Ok(Self {
            anchor: match self.anchor {
                Some(_) => Some(self.anchor_point(buffer)?),
                None => None,
            },
            ..self
        })
    }

    /// Returns the state after the text changed under this window.
    ///
    /// The cursor, the anchor, and the first visible line move with their lines,
    /// as Neovim moves them in a window that did not make the change. A removed
    /// line leaves the cursor on the line in front of it. `splices` is empty for
    /// a replacement text, so the positions then only clamp into the text.
    pub fn following(
        self,
        buffer: &TextBuffer,
        splices: &[LineSplice],
        limit: ColumnLimit,
        display: &DisplaySettings,
    ) -> TextRead<Self> {
        let cursor = self.cursor.line().get();
        let (line, column) = match followed_line(cursor, splices) {
            FollowedLine::Kept(line) => (line, self.cursor.column().get()),
            FollowedLine::Removed(line) => (line, 0),
        };
        let cursor =
            Cursor::clamped_with_preferred(buffer, line, column, self.cursor.preferred(), limit)?;
        let anchor = self.anchor.map(|anchor| {
            let moved = match followed_line(anchor.line.get(), splices) {
                FollowedLine::Kept(line) | FollowedLine::Removed(line) => line,
            };
            AnchorPoint {
                line: buffer
                    .line_index(moved.min(buffer.line_count() - 1))
                    .expect("the clamp keeps the line index inside the buffer"),
                column: anchor.column,
            }
        });
        // Lines that arrive at the first visible line show, so it stays.
        let first_line = splices
            .iter()
            .fold(self.viewport.first_line(), |line, splice| {
                if splice.removed == 0 && line == splice.first {
                    return line;
                }
                match followed_line(line, slice::from_ref(splice)) {
                    FollowedLine::Kept(line) | FollowedLine::Removed(line) => line,
                }
            })
            .min(buffer.line_count() - 1);
        Self {
            cursor,
            anchor,
            viewport: self.viewport.with_first_line(first_line),
        }
        .with_anchor_inside(buffer)?
        .reconciled(buffer, display)
    }

    /// Moves the viewport until the cursor of this window keeps the margins.
    ///
    /// Every window reconciles against its own cursor and its own buffer, so a
    /// scroll in one window moves no other window.
    pub fn reconciled(self, buffer: &TextBuffer, display: &DisplaySettings) -> TextRead<Self> {
        Ok(Self {
            viewport: self.viewport.reconciled(buffer, self.cursor, display)?,
            ..self
        })
    }

    /// Moves the viewport after a cursor move or a text change.
    ///
    /// See [`Viewport::with_margin`]. It restores the margin that a wheel step
    /// to the buffer end can leave open.
    pub fn with_margin(self, buffer: &TextBuffer, display: &DisplaySettings) -> TextRead<Self> {
        Ok(Self {
            viewport: self.viewport.with_margin(buffer, self.cursor, display)?,
            ..self
        })
    }

    /// Scrolls this window down, as a wheel does, and keeps its cursor inside
    /// the scroll margin.
    ///
    /// The last line can reach the top row. The window never scrolls up.
    pub fn scrolled_down(
        self,
        buffer: &TextBuffer,
        rows: usize,
        limit: ColumnLimit,
        display: &DisplaySettings,
    ) -> TextRead<Self> {
        self.with_scrolled_viewport(
            buffer,
            self.viewport
                .scrolled_down(buffer.line_count().saturating_sub(1), rows),
            limit,
            display,
        )
    }

    /// Scrolls this window down, as a drag below the window does, and stops
    /// when the last line reaches the bottom row.
    pub fn scrolled_down_to_last_page(
        self,
        buffer: &TextBuffer,
        rows: usize,
        limit: ColumnLimit,
        display: &DisplaySettings,
    ) -> TextRead<Self> {
        self.with_scrolled_viewport(
            buffer,
            self.viewport
                .scrolled_down_to_last_page(buffer.line_count().saturating_sub(1), rows),
            limit,
            display,
        )
    }

    /// Scrolls this window up and keeps its cursor inside the scroll margin.
    pub fn scrolled_up(
        self,
        buffer: &TextBuffer,
        rows: usize,
        limit: ColumnLimit,
        display: &DisplaySettings,
    ) -> TextRead<Self> {
        self.with_scrolled_viewport(buffer, self.viewport.scrolled_up(rows), limit, display)
    }

    fn with_scrolled_viewport(
        self,
        buffer: &TextBuffer,
        viewport: Viewport,
        limit: ColumnLimit,
        display: &DisplaySettings,
    ) -> TextRead<Self> {
        let first = viewport.first_line();
        let height = usize::from(viewport.height_rows().get());
        let buffer_last = buffer.line_count().saturating_sub(1);
        let last = first
            .saturating_add(height.saturating_sub(1))
            .min(buffer_last);
        let margin = usize::from(display.scrolloff_rows).min((height - 1) / 2);
        // The last line can be the top row, so the margin above the cursor
        // stops at the last line.
        let first_cursor = if first == 0 {
            0
        } else {
            first.saturating_add(margin).min(buffer_last)
        };
        let last_cursor = if last == buffer_last {
            buffer_last
        } else {
            last.saturating_sub(margin)
        };
        debug_assert!(
            first_cursor <= last_cursor,
            "the reduced margin leaves at least one legal cursor row"
        );
        let line = self.cursor.line().get().clamp(first_cursor, last_cursor);
        Ok(Self {
            cursor: Cursor::clamped(buffer, line, self.cursor.column().get(), limit)?,
            viewport,
            ..self
        })
    }

    /// Returns the anchor of the window, clamped to the current buffer.
    ///
    /// A window without an anchor answers with the point of its cursor, which
    /// is where a new Visual selection starts. An edit can shorten the anchor
    /// line, so the column clamps to that line.
    pub(super) fn anchor_point(self, buffer: &TextBuffer) -> TextRead<AnchorPoint> {
        let (line, column) = self
            .anchor
            .map_or((self.cursor.line(), self.cursor.column()), |anchor| {
                (anchor.line, anchor.column)
            });
        let line = buffer
            .line_index(line.get().min(buffer.line_count() - 1))
            .expect("the clamp keeps the line index inside the buffer");
        let column = buffer
            .source_column(line, column.get().min(buffer.line_len_chars(line)?))?
            .expect("the clamp keeps the column inside the anchor line");
        Ok(AnchorPoint { line, column })
    }
}

/// Where one line of the old text stands in the new text.
#[derive(Clone, Copy)]
enum FollowedLine {
    /// The line, or a line that replaced it, stands here.
    Kept(usize),
    /// The change removed the line, and this line stands in its place.
    Removed(usize),
}

fn followed_line(line: usize, splices: &[LineSplice]) -> FollowedLine {
    let mut followed = FollowedLine::Kept(line);
    for splice in splices {
        let (FollowedLine::Kept(line) | FollowedLine::Removed(line)) = followed;
        if line < splice.first {
            continue;
        }
        if line >= splice.first + splice.removed {
            let moved = line - splice.removed + splice.inserted;
            followed = match followed {
                FollowedLine::Kept(_) => FollowedLine::Kept(moved),
                FollowedLine::Removed(_) => FollowedLine::Removed(moved),
            };
        } else if line - splice.first >= splice.inserted {
            followed = FollowedLine::Removed((splice.first + splice.inserted).saturating_sub(1));
        }
    }
    followed
}
