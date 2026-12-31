//! The pointer gestures: the press, the drag, the release, the wheel, and the
//! drag of a window border.
//!
//! The unit owns the gesture that spans several events. The coordinator
//! resolves the layer under the pointer, calls the unit, and applies the
//! effects (D-039). See `docs/input-actions.md` and `docs/windows.md`.

use std::mem;
use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::Rect;

use kvim_core::{CharPosition, TextRead};
use kvim_editor::{ColumnLimit, EditingState};
use kvim_input::Mode;
use kvim_terminal::CellPosition;
use kvim_ui::{
    BorderId, Cell, LayoutChange, Orientation, RegionKind, ScrollDirection, WindowId, contains_cell,
};
use kvim_workspace::{BufferId, Buffers};

use super::effect::Step;
use super::env::Env;
use super::types::Redraw;
use crate::buffer_view::text_surface_geometry;
use crate::pointer::source_at_cell;
use crate::source_presentation::source_area;
use crate::tree::tree_body_geometry;
use crate::window::Windows;

/// The pointer state that outlives one event.
#[derive(Debug, Default)]
pub(super) struct PointerState {
    /// The one viewport that a wheel event moved before `settle` runs.
    pub(super) scrolled: Option<PointerScrollTarget>,
    /// The gesture that spans several events, or the legal idle state.
    gesture: PointerGesture,
}

/// The one gesture that spans several pointer events.
///
/// A press starts at most one of a buffer drag, a border drag, and a sidebar
/// click, and every press drops the sequence of the one before. The three
/// therefore exclude each other, and the enum states that. The wrapped state
/// is never its idle value.
#[derive(Debug, Default)]
enum PointerGesture {
    #[default]
    Idle,
    /// A press in a buffer holds its anchor.
    Drag(PointerDragState),
    /// A press on a window border holds the border.
    Border(BorderDragState),
    /// The bounded physical click sequence used for sidebar activation.
    Sidebar(SidebarClickState),
}

/// The disjoint borrows that a pointer gesture needs.
pub(super) struct PointerCx<'a> {
    /// The window tree. Scrolls and the border drag change it.
    pub(super) windows: &'a mut Windows,
    /// The loaded buffers, read for positions.
    pub(super) buffers: &'a Buffers,
    /// The editing state, which a press and a drag move.
    pub(super) editing: &'a mut EditingState,
    /// What the host gave the editor.
    pub(super) env: &'a Env,
    /// Whether the focused window shows a source presentation.
    pub(super) presented: bool,
    /// The first tree line that the sidebar shows.
    pub(super) tree_first_line: usize,
}

impl PointerCx<'_> {
    /// Returns the column limit of a scroll in one window.
    ///
    /// Only the focused window is in the active mode, so a scroll in Insert mode
    /// keeps the cursor behind the last character there.
    fn scroll_limit(&self, window: WindowId) -> ColumnLimit {
        if window == self.windows.focused_window() {
            self.editing.column_limit()
        } else {
            ColumnLimit::LastCharacter
        }
    }

    /// Splits the area of one window into its source rows and its panel.
    fn source_area(&self, window: WindowId, area: Rect) -> (Rect, Option<Rect>) {
        source_area(
            area,
            window == self.windows.focused_region() && self.presented,
        )
    }
}

/// The press that lands in the text of one window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SurfacePress {
    pub(super) window: WindowId,
    pub(super) buffer: BufferId,
    pub(super) line: usize,
    pub(super) column: usize,
    /// Whether the press starts a drag, which only a text column does.
    pub(super) text_press: bool,
}

/// What the coordinator applies after a pointer gesture ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PointerEffect {
    /// The gesture changed nothing visible.
    None,
    /// The gesture changed the layout.
    Redraw,
    /// The automatic indent settles after the cursor of the focused window moved.
    Settle,
    /// A press selects this tree row.
    TreeRow(usize),
    /// A press focuses a window and places the cursor in it.
    Focus(SurfacePress),
}

impl PointerState {
    /// Starts one press. It ends the buffer drag and takes the click sequence
    /// of the press before.
    pub(super) fn begin_press(&mut self) -> SidebarClickState {
        self.set_drag(PointerDragState::Idle);
        self.take_sidebar_click()
    }

    /// Scrolls the text of one window by the wheel.
    pub(super) fn wheel_window(
        &mut self,
        cx: PointerCx<'_>,
        window: WindowId,
        rows: u32,
        direction: ScrollDirection,
    ) -> TextRead<Step<PointerEffect>> {
        let Some(buffer) = cx.windows.buffer(window) else {
            return Ok(Step::done(Redraw::Skipped));
        };
        let limit = cx.scroll_limit(window);
        let Some(file) = cx.buffers.get(buffer) else {
            return Ok(Step::done(Redraw::Skipped));
        };
        let Some(state) = cx.windows.state_mut(window) else {
            return Ok(Step::done(Redraw::Skipped));
        };
        let display = &cx.env.settings.display;
        *state = if direction == ScrollDirection::Down {
            state.scrolled_down(file.text(), rows as usize, limit, display)?
        } else {
            state.scrolled_up(file.text(), rows as usize, limit, display)?
        };
        self.scrolled = Some(PointerScrollTarget::Window(window));
        let mut step = Step::done(Redraw::Needed);
        if window == cx.windows.focused_window() {
            step.effects.push(PointerEffect::Settle);
        }
        Ok(step)
    }

    /// Finds the tree row that a press on the sidebar selects.
    pub(super) fn press_sidebar(
        cx: &PointerCx<'_>,
        sidebar: WindowId,
        cell: Cell,
    ) -> PointerEffect {
        let Some(area) = cx.windows.layout().area(sidebar) else {
            return PointerEffect::None;
        };
        let Some(geometry) = tree_body_geometry(area, &cx.env.settings.display) else {
            return PointerEffect::None;
        };
        // The title row and the reserved scrollbar column carry no entry, so a
        // press on either one selects nothing.
        if !contains_cell(geometry.content, cell) {
            return PointerEffect::None;
        }
        let body_row = cell.row().saturating_sub(geometry.content.y);
        PointerEffect::TreeRow(cx.tree_first_line.saturating_add(usize::from(body_row)))
    }

    /// Advances the click sequence after a press selected one entry and reports
    /// whether the press is the second of a double click.
    pub(super) fn sidebar_pressed(
        &mut self,
        previous: SidebarClickState,
        path: PathBuf,
        position: CellPosition,
        now: Duration,
        interval: Duration,
    ) -> bool {
        let double = match previous {
            SidebarClickState::AwaitingSecondPress(click) => {
                click.path == path && now >= click.at && now - click.at <= interval
            }
            SidebarClickState::Idle | SidebarClickState::AwaitingRelease(_) => false,
        };
        let click = if double {
            SidebarClickState::Idle
        } else {
            SidebarClickState::AwaitingRelease(SidebarClick {
                path,
                at: now,
                position,
            })
        };
        self.set_sidebar_click(click);
        double
    }

    /// Finds the position that a press in the text of one window names.
    pub(super) fn press_surface(
        cx: &PointerCx<'_>,
        window: WindowId,
        position: CellPosition,
    ) -> TextRead<PointerEffect> {
        let Some(area) = cx.windows.layout().area(window) else {
            return Ok(PointerEffect::None);
        };
        let Some(buffer) = cx.windows.buffer(window) else {
            return Ok(PointerEffect::None);
        };
        let (source_area, _) = cx.source_area(window, area);
        let Some(file) = cx.buffers.get(buffer) else {
            return Ok(PointerEffect::None);
        };
        let display = &cx.env.settings.display;
        let geometry = text_surface_geometry(source_area, file.text(), display);
        let text_press = geometry.is_text_column(position.column());
        let Some(state) = cx.windows.state(window) else {
            return Ok(PointerEffect::None);
        };
        let Some(at) = source_at_cell(
            file.text(),
            source_area,
            display,
            usize::from(cx.env.settings.indent.tab_width.get()),
            state.first_line(),
            state.left_column(),
            position,
        )?
        else {
            return Ok(PointerEffect::None);
        };
        Ok(PointerEffect::Focus(SurfacePress {
            window,
            buffer,
            line: file.text().char_to_line(at)?.get(),
            column: file.text().char_to_column(at)?.get(),
            text_press,
        }))
    }

    /// Places the cursor of a press in the focused window and starts the drag.
    ///
    /// Reports whether the buffer and the window state still exist.
    pub(super) fn place_cursor(
        &mut self,
        cx: PointerCx<'_>,
        press: SurfacePress,
    ) -> TextRead<bool> {
        let Some(file) = cx.buffers.get(press.buffer) else {
            return Ok(false);
        };
        let Some(state) = cx.windows.state_mut(press.window) else {
            return Ok(false);
        };
        if matches!(
            cx.editing.mode(),
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            cx.editing.enter_mode(file.text(), state, Mode::Normal)?;
        }
        cx.editing
            .move_to(file.text(), state, press.line, press.column)?;
        if press.text_press {
            let anchor = state.cursor().position(file.text())?;
            self.set_drag(PointerDragState::Dragging {
                window: press.window,
                buffer: press.buffer,
                anchor,
            });
        }
        Ok(true)
    }

    /// Scrolls the window under a buffer drag when the pointer leaves its text.
    ///
    /// Returns `None` when the drag ended, and otherwise whether the focused
    /// window scrolled and the indent must settle before the selection moves.
    pub(super) fn drag_scroll(
        &mut self,
        cx: PointerCx<'_>,
        position: CellPosition,
    ) -> TextRead<Option<bool>> {
        let PointerDragState::Dragging { window, buffer, .. } = self.drag() else {
            return Ok(None);
        };
        let Some(area) = cx.windows.layout().area(window) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        };
        if cx.windows.buffer(window) != Some(buffer)
            || !cx
                .windows
                .layout()
                .regions()
                .iter()
                .any(|region| region.id == window && region.kind == RegionKind::Surface)
        {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        }
        let (source_area, panel) = cx.source_area(window, area);
        if panel
            .is_some_and(|panel| contains_cell(panel, Cell::new(position.column(), position.row())))
        {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        }
        let Some(file) = cx.buffers.get(buffer) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        };
        let display = &cx.env.settings.display;
        let geometry = text_surface_geometry(source_area, file.text(), display);
        if geometry.content.is_empty() {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        }
        let scroll_down = position.row() >= geometry.content.bottom();
        let scroll_up = position.row() < geometry.content.y;
        if !scroll_up && !scroll_down {
            return Ok(Some(false));
        }
        let limit = cx.scroll_limit(window);
        let Some(state) = cx.windows.state_mut(window) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(None);
        };
        let rows = usize::from(cx.env.settings.mouse.scroll_rows);
        *state = if scroll_down {
            state.scrolled_down_to_last_page(file.text(), rows, limit, display)?
        } else {
            state.scrolled_up(file.text(), rows, limit, display)?
        };
        self.scrolled = Some(PointerScrollTarget::Window(window));
        Ok(Some(window == cx.windows.focused_window()))
    }

    /// Extends the selection of a buffer drag to the pointer.
    ///
    /// Returns `false` when the drag ended instead.
    pub(super) fn drag_select(
        &mut self,
        cx: PointerCx<'_>,
        position: CellPosition,
    ) -> TextRead<bool> {
        let PointerDragState::Dragging {
            window,
            buffer,
            anchor,
        } = self.drag()
        else {
            return Ok(false);
        };
        let Some(area) = cx.windows.layout().area(window) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(false);
        };
        let (source_area, _) = cx.source_area(window, area);
        let Some(file) = cx.buffers.get(buffer) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(false);
        };
        let display = &cx.env.settings.display;
        let geometry = text_surface_geometry(source_area, file.text(), display);
        let text_top = geometry.content.y;
        let text_bottom = geometry.content.bottom();
        let text_left = geometry
            .content
            .x
            .saturating_add(geometry.gutter)
            .min(geometry.content.right().saturating_sub(1));
        let column = position
            .column()
            .clamp(text_left, geometry.content.right().saturating_sub(1));
        let row = position
            .row()
            .clamp(text_top, text_bottom.saturating_sub(1));
        let cell = CellPosition::new(column, row);
        let Some(state) = cx.windows.state(window) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(false);
        };
        let Some(head) = source_at_cell(
            file.text(),
            source_area,
            display,
            usize::from(cx.env.settings.indent.tab_width.get()),
            state.first_line(),
            state.left_column(),
            cell,
        )?
        else {
            self.set_drag(PointerDragState::Idle);
            return Ok(false);
        };
        let anchor_line = file.text().char_to_line(anchor)?.get();
        let anchor_column = file.text().char_to_column(anchor)?.get();
        let head_line = file.text().char_to_line(head)?.get();
        let head_column = file.text().char_to_column(head)?.get();
        let Some(state) = cx.windows.state_mut(window) else {
            self.set_drag(PointerDragState::Idle);
            return Ok(false);
        };
        cx.editing
            .move_to(file.text(), state, anchor_line, anchor_column)?;
        cx.editing.enter_mode(file.text(), state, Mode::Normal)?;
        cx.editing.enter_mode(file.text(), state, Mode::Visual)?;
        cx.editing
            .move_to(file.text(), state, head_line, head_column)?;
        Ok(true)
    }

    /// Returns the buffer drag.
    pub(super) fn drag(&self) -> PointerDragState {
        match self.gesture {
            PointerGesture::Drag(drag) => drag,
            _ => PointerDragState::Idle,
        }
    }

    /// Replaces the buffer drag. The idle state ends only a buffer drag.
    pub(super) fn set_drag(&mut self, drag: PointerDragState) {
        match drag {
            PointerDragState::Idle => {
                if matches!(self.gesture, PointerGesture::Drag(_)) {
                    self.gesture = PointerGesture::Idle;
                }
            }
            PointerDragState::Dragging { .. } => {
                debug_assert!(
                    matches!(self.gesture, PointerGesture::Idle | PointerGesture::Drag(_)),
                    "a press starts one gesture"
                );
                self.gesture = PointerGesture::Drag(drag);
            }
        }
    }

    /// Returns the border drag.
    pub(super) fn border(&self) -> BorderDragState {
        match self.gesture {
            PointerGesture::Border(border) => border,
            _ => BorderDragState::Idle,
        }
    }

    /// Replaces the border drag. The idle state ends only a border drag.
    pub(super) fn set_border(&mut self, border: BorderDragState) {
        match border {
            BorderDragState::Idle => {
                if matches!(self.gesture, PointerGesture::Border(_)) {
                    self.gesture = PointerGesture::Idle;
                }
            }
            BorderDragState::Pending { .. } | BorderDragState::Capturing { .. } => {
                debug_assert!(
                    matches!(
                        self.gesture,
                        PointerGesture::Idle | PointerGesture::Border(_)
                    ),
                    "a press starts one gesture"
                );
                self.gesture = PointerGesture::Border(border);
            }
        }
    }

    /// Takes the sidebar click and leaves no click behind.
    pub(super) fn take_sidebar_click(&mut self) -> SidebarClickState {
        match mem::take(&mut self.gesture) {
            PointerGesture::Sidebar(click) => click,
            other => {
                self.gesture = other;
                SidebarClickState::Idle
            }
        }
    }

    /// Replaces the sidebar click. The idle state ends only a sidebar click.
    pub(super) fn set_sidebar_click(&mut self, click: SidebarClickState) {
        match click {
            SidebarClickState::Idle => {
                if matches!(self.gesture, PointerGesture::Sidebar(_)) {
                    self.gesture = PointerGesture::Idle;
                }
            }
            SidebarClickState::AwaitingRelease(_) | SidebarClickState::AwaitingSecondPress(_) => {
                debug_assert!(
                    matches!(
                        self.gesture,
                        PointerGesture::Idle | PointerGesture::Sidebar(_)
                    ),
                    "a press starts one gesture"
                );
                self.gesture = PointerGesture::Sidebar(click);
            }
        }
    }

    /// Ends the buffer drag and the border drag.
    pub(super) fn cancel_drags(&mut self) {
        self.set_drag(PointerDragState::Idle);
        self.set_border(BorderDragState::Idle);
    }

    /// Ends the drags at a button release and advances the sidebar click.
    ///
    /// `selected` is the path that the sidebar selects now.
    pub(super) fn release(&mut self, position: CellPosition, selected: Option<PathBuf>) {
        self.cancel_drags();
        let click = match self.take_sidebar_click() {
            SidebarClickState::AwaitingRelease(click)
                if click.position == position && selected.as_ref() == Some(&click.path) =>
            {
                SidebarClickState::AwaitingSecondPress(click)
            }
            SidebarClickState::Idle
            | SidebarClickState::AwaitingRelease(_)
            | SidebarClickState::AwaitingSecondPress(_) => SidebarClickState::Idle,
        };
        self.set_sidebar_click(click);
    }

    /// Holds the borders under one pressed cell, if the cell names any.
    ///
    /// A press can land where a vertical and a horizontal border cross, so the
    /// capture keeps both and waits for the first movement to select one. The
    /// return value reports whether the press belongs to a border at all.
    pub(super) fn begin_border_drag(&mut self, windows: &Windows, position: CellPosition) -> bool {
        let cell = Cell::new(position.column(), position.row());
        let mut vertical = None;
        let mut horizontal = None;
        for border in windows.layout().borders() {
            if !contains_cell(border.area(), cell) {
                continue;
            }
            match border.orientation() {
                Orientation::Vertical => vertical = Some(border.id()),
                Orientation::Horizontal => horizontal = Some(border.id()),
            }
        }
        if vertical.is_none() && horizontal.is_none() {
            return false;
        }
        self.set_border(BorderDragState::Pending {
            vertical,
            horizontal,
            at: position,
        });
        true
    }

    /// Moves the captured border to the cell that the pointer reports.
    ///
    /// The delta is the movement along the axis of the border since the last
    /// reported cell, so the border follows the pointer without drift. A border
    /// that the layout no longer publishes ends the capture.
    pub(super) fn handle_border_drag(
        &mut self,
        cx: PointerCx<'_>,
        position: CellPosition,
    ) -> PointerEffect {
        let (border, at) = match self.border() {
            BorderDragState::Idle => return PointerEffect::None,
            BorderDragState::Capturing { border, at } => (border, at),
            BorderDragState::Pending {
                vertical,
                horizontal,
                at,
            } => {
                let columns = i32::from(position.column()) - i32::from(at.column());
                let rows = i32::from(position.row()) - i32::from(at.row());
                if columns == 0 && rows == 0 {
                    return PointerEffect::None;
                }
                // The dominant axis of the first movement selects the border. A
                // vertical border moves across columns, so it answers a
                // movement along that axis.
                let chosen = if columns.abs() >= rows.abs() {
                    vertical.or(horizontal)
                } else {
                    horizontal.or(vertical)
                };
                let Some(border) = chosen else {
                    self.set_border(BorderDragState::Idle);
                    return PointerEffect::None;
                };
                (border, at)
            }
        };
        let Some(placement) = cx.windows.layout().border(border) else {
            self.set_border(BorderDragState::Idle);
            return PointerEffect::None;
        };
        let delta = match placement.orientation() {
            Orientation::Vertical => i32::from(position.column()) - i32::from(at.column()),
            Orientation::Horizontal => i32::from(position.row()) - i32::from(at.row()),
        };
        self.set_border(BorderDragState::Capturing {
            border,
            at: position,
        });
        if delta == 0 {
            return PointerEffect::None;
        }
        // The window views follow the new rectangles inside `resize_border`. A
        // border move changes no focus, so no other state follows it.
        match cx.windows.resize_border(border, delta) {
            LayoutChange::Changed => PointerEffect::Redraw,
            LayoutChange::Unchanged => PointerEffect::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum PointerDragState {
    #[default]
    Idle,
    Dragging {
        window: WindowId,
        buffer: BufferId,
        anchor: CharPosition,
    },
}

/// The border that a pointer drag moves.
///
/// A press can land on the one cell where a vertical and a horizontal border
/// cross. The state then holds both candidates, and the first movement selects
/// the one whose orientation matches the dominant axis of that movement. The
/// state holds at most one border for each orientation, so it stays bounded.
/// See `docs/windows.md`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum BorderDragState {
    /// No press holds a border.
    #[default]
    Idle,
    /// A press holds the borders under one cell, and no movement chose one.
    Pending {
        vertical: Option<BorderId>,
        horizontal: Option<BorderId>,
        at: CellPosition,
    },
    /// One border follows the pointer.
    Capturing { border: BorderId, at: CellPosition },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SidebarClick {
    path: PathBuf,
    at: Duration,
    position: CellPosition,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum SidebarClickState {
    #[default]
    Idle,
    AwaitingRelease(SidebarClick),
    AwaitingSecondPress(SidebarClick),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PointerScrollTarget {
    Window(WindowId),
    Tree,
    Completion,
    Picker,
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
