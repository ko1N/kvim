//! The pointer input of the session: clicks, drags, the wheel, and the drag of
//! a window border.
//!
//! See `docs/input-actions.md` and `docs/windows.md`.

use crate::completion;
use std::mem;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::Duration;

use kvim_core::CharPosition;
use kvim_editor::{ColumnLimit, EditingState};
use kvim_input::Mode;
use kvim_terminal::{
    CellPosition, PointerAction, PointerButton, PointerEvent, PointerWheel, PointerWheelDirection,
};
use kvim_ui::{
    BorderId, Cell, HitTarget, LayoutChange, ListItem, Orientation, OverlayInput, PointerOverlay,
    RegionKind, ScrollDirection, WindowId, contains_cell, hit_test,
};
use kvim_workspace::BufferId;

use super::super::window::Windows;
use super::Session;
use super::confirm::dialog_pointer_event;
use super::types::Redraw;
use crate::buffer_view::text_surface_geometry;
use crate::chrome::shell_areas;
use crate::completion::completion_menu_layout;
use crate::picker::picker_areas;
use crate::pointer::source_at_cell;
use crate::tree::tree_body_geometry;

impl Session {
    /// Applies what a pointer gesture decided.
    fn apply_pointer_effect(&mut self, effect: PointerEffect) -> Redraw {
        match effect {
            PointerEffect::None => Redraw::Skipped,
            PointerEffect::Redraw => Redraw::Needed,
        }
    }

    pub(super) fn handle_pointer(&mut self, pointer: PointerEvent, now: Duration) -> Redraw {
        if self.confirmation.open.is_some() {
            return self.drive_confirmation_pointer(dialog_pointer_event(pointer));
        }
        match pointer.action() {
            PointerAction::Wheel(wheel) => self.handle_pointer_wheel(pointer, wheel),
            PointerAction::Press(PointerButton::Left) => self.handle_pointer_click(pointer, now),
            PointerAction::Drag(PointerButton::Left) => self.handle_pointer_drag(pointer),
            PointerAction::Release(PointerButton::Left) => {
                self.pointer
                    .release(pointer.position(), self.sidebar.tree.selected_entry_path());
                Redraw::Skipped
            }
            PointerAction::Press(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Release(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Drag(PointerButton::Right | PointerButton::Middle)
            | PointerAction::Motion => {
                self.pointer.cancel_drags();
                Redraw::Skipped
            }
        }
    }

    fn handle_pointer_wheel(&mut self, pointer: PointerEvent, wheel: PointerWheel) -> Redraw {
        let rows =
            u32::from(self.env.settings.mouse.scroll_rows).saturating_mul(u32::from(wheel.ticks()));
        let direction = match wheel.direction() {
            PointerWheelDirection::Down => ScrollDirection::Down,
            PointerWheelDirection::Up => ScrollDirection::Up,
            PointerWheelDirection::Left | PointerWheelDirection::Right => return Redraw::Skipped,
        };
        let cell = Cell::new(pointer.position().column(), pointer.position().row());
        if let Some(picker) = self.picker.open.as_mut() {
            let areas = picker_areas(self.env.area);
            if contains_cell(areas.results, cell) {
                picker.scroll(rows, direction, usize::from(areas.results.height));
                self.pointer.scrolled = Some(PointerScrollTarget::Picker);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }
        if let Some(layout) = self.completion_layout()
            && contains_cell(layout.area, cell)
        {
            let Some(prompt) = self.prompt.line.as_mut() else {
                debug_assert!(false, "the completion layout belongs to an open prompt");
                return Redraw::Skipped;
            };
            let Some(completion) = prompt.completion.as_ref() else {
                debug_assert!(false, "the completion layout belongs to an open completion");
                return Redraw::Skipped;
            };
            prompt
                .completion_viewport
                .set_height_rows(u16::try_from(layout.shown).unwrap_or(u16::MAX));
            prompt.completion_viewport.scroll(
                completion
                    .candidates()
                    .iter()
                    .map(|_| ListItem::new(NonZeroU16::MIN)),
                rows,
                direction,
            );
            self.pointer.scrolled = Some(PointerScrollTarget::Completion);
            return Redraw::Needed;
        }
        let overlays = self.pointer_overlays();
        let surfaces: Vec<_> = self
            .windows
            .layout()
            .regions()
            .iter()
            .map(|region| kvim_ui::SurfacePlacement {
                region: region.id,
                kind: region.kind,
                area: region.area,
                surface: (),
            })
            .collect();
        match hit_test(&surfaces, &overlays, cell) {
            HitTarget::Overlay(()) | HitTarget::Chrome => Redraw::Skipped,
            HitTarget::Sidebar(sidebar) => {
                if Some(sidebar) != self.sidebar.region {
                    return Redraw::Skipped;
                }
                self.sidebar.tree.scroll(rows, direction);
                self.pointer.scrolled = Some(PointerScrollTarget::Tree);
                Redraw::Needed
            }
            HitTarget::Surface(window) => {
                let Some(buffer) = self.windows.buffer(window) else {
                    return Redraw::Skipped;
                };
                let limit = self.scroll_limit(window);
                let Some(file) = self.buffers.get(buffer) else {
                    return Redraw::Skipped;
                };
                let Some(state) = self.windows.state_mut(window) else {
                    return Redraw::Skipped;
                };
                *state = if direction == ScrollDirection::Down {
                    state.scrolled_down(
                        file.text(),
                        rows as usize,
                        limit,
                        &self.env.settings.display,
                    )
                } else {
                    state.scrolled_up(
                        file.text(),
                        rows as usize,
                        limit,
                        &self.env.settings.display,
                    )
                };
                self.pointer.scrolled = Some(PointerScrollTarget::Window(window));
                if window == self.windows.focused_window() {
                    self.settle_pointer_move();
                }
                Redraw::Needed
            }
        }
    }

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

    fn handle_pointer_click(&mut self, pointer: PointerEvent, now: Duration) -> Redraw {
        self.pointer.set_drag(PointerDragState::Idle);
        let previous_sidebar_click = self.pointer.take_sidebar_click();
        let cell = Cell::new(pointer.position().column(), pointer.position().row());
        if let Some(picker) = self.picker.open.as_mut() {
            let area = picker_areas(self.env.area).results;
            if contains_cell(area, cell) {
                let row = picker
                    .first_row()
                    .saturating_add(usize::from(cell.row().saturating_sub(area.y)));
                if !picker.select_row(row) {
                    return Redraw::Skipped;
                }
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }
        if let Some(layout) = self.completion_layout()
            && contains_cell(layout.area, cell)
        {
            let offset = usize::from(cell.row().saturating_sub(layout.area.y));
            if offset < layout.shown {
                let Some(prompt) = self.prompt.line.as_mut() else {
                    debug_assert!(false, "the completion layout belongs to an open prompt");
                    return Redraw::Skipped;
                };
                let Some(completion) = prompt.completion.as_mut() else {
                    debug_assert!(false, "the completion layout belongs to an open completion");
                    return Redraw::Skipped;
                };
                let row = layout.first.saturating_add(offset);
                if !completion.select_row(row) {
                    return Redraw::Skipped;
                }
                let selected = completion.selected().to_owned();
                let _ = prompt.line.write(selected);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        }

        let overlays = self.pointer_overlays();
        let surfaces: Vec<_> = self
            .windows
            .layout()
            .regions()
            .iter()
            .map(|region| kvim_ui::SurfacePlacement {
                region: region.id,
                kind: region.kind,
                area: region.area,
                surface: (),
            })
            .collect();
        let target = hit_test(&surfaces, &overlays, cell);
        // A border lies inside a published region, so it takes the press before
        // that region. An interactive overlay still outranks it.
        if !matches!(target, HitTarget::Overlay(()))
            && self
                .pointer
                .begin_border_drag(&self.windows, pointer.position())
        {
            return Redraw::Skipped;
        }
        match target {
            HitTarget::Overlay(()) | HitTarget::Chrome => Redraw::Skipped,
            HitTarget::Sidebar(sidebar) => {
                if Some(sidebar) != self.sidebar.region {
                    return Redraw::Skipped;
                }
                let Some(area) = self.windows.layout().area(sidebar) else {
                    return Redraw::Skipped;
                };
                let Some(geometry) = tree_body_geometry(area, &self.env.settings.display) else {
                    return Redraw::Skipped;
                };
                // The title row and the reserved scrollbar column carry no
                // entry, so a press on either one selects nothing.
                if !contains_cell(geometry.content, cell) {
                    return Redraw::Skipped;
                }
                let body_row = cell.row().saturating_sub(geometry.content.y);
                let row = usize::try_from(self.sidebar.tree.view().first_line())
                    .unwrap_or(usize::MAX)
                    .saturating_add(usize::from(body_row));
                if !self.sidebar.tree.select_row(row) {
                    return Redraw::Skipped;
                }
                let Some(path) = self.sidebar.tree.selected_entry_path() else {
                    debug_assert!(false, "a selected tree row names one selectable path");
                    return Redraw::Skipped;
                };
                let focus_changed = self.windows.focused_region() != sidebar;
                self.windows.focus_region(sidebar);
                if focus_changed {
                    self.resolver.reset();
                    self.sync_context();
                }
                let double = match previous_sidebar_click {
                    SidebarClickState::AwaitingSecondPress(click) => {
                        click.path == path
                            && now >= click.at
                            && now - click.at <= self.env.settings.mouse.double_click_interval
                    }
                    SidebarClickState::Idle | SidebarClickState::AwaitingRelease(_) => false,
                };
                let click = if double {
                    SidebarClickState::Idle
                } else {
                    SidebarClickState::AwaitingRelease(SidebarClick {
                        path,
                        at: now,
                        position: pointer.position(),
                    })
                };
                self.pointer.set_sidebar_click(click);
                if double {
                    self.open_selected_entry()
                } else {
                    Redraw::Needed
                }
            }
            HitTarget::Surface(window) => {
                let Some(area) = self.windows.layout().area(window) else {
                    return Redraw::Skipped;
                };
                let Some(buffer) = self.windows.buffer(window) else {
                    return Redraw::Skipped;
                };
                let (source_area, _) = self.source_area(window, area);
                let text_press = {
                    let Some(file) = self.buffers.get(buffer) else {
                        return Redraw::Skipped;
                    };
                    let geometry =
                        text_surface_geometry(source_area, file.text(), &self.env.settings.display);
                    geometry.is_text_column(pointer.position().column())
                };
                let (line, column) = {
                    let Some(file) = self.buffers.get(buffer) else {
                        return Redraw::Skipped;
                    };
                    let Some(state) = self.windows.state(window) else {
                        return Redraw::Skipped;
                    };
                    let Some(position) = source_at_cell(
                        file.text(),
                        source_area,
                        &self.env.settings.display,
                        usize::from(self.env.settings.indent.tab_width.get()),
                        state.first_line(),
                        state.left_column(),
                        pointer.position(),
                    ) else {
                        return Redraw::Skipped;
                    };
                    (
                        file.text().char_to_line(position).get(),
                        file.text().char_to_column(position).get(),
                    )
                };
                let focus_changed = self.windows.focused_region() != window;
                self.windows.focus_region(window);
                self.follow_focused_window();
                let Some(file) = self.buffers.get(buffer) else {
                    return Redraw::Skipped;
                };
                let Some(state) = self.windows.state_mut(window) else {
                    return Redraw::Skipped;
                };
                if matches!(
                    self.editing.mode(),
                    Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                ) {
                    self.editing.enter_mode(file.text(), state, Mode::Normal);
                }
                self.editing.move_to(file.text(), state, line, column);
                if text_press {
                    let anchor = state.cursor().position(file.text());
                    self.pointer.set_drag(PointerDragState::Dragging {
                        window,
                        buffer,
                        anchor,
                    });
                }
                self.settle_pointer_move();
                if focus_changed {
                    self.resolver.reset();
                }
                self.sync_context();
                self.pointer.set_sidebar_click(SidebarClickState::Idle);
                Redraw::Needed
            }
        }
    }

    fn handle_pointer_drag(&mut self, pointer: PointerEvent) -> Redraw {
        // A border capture owns every drag until the button goes up, so the
        // buffer under the pointer keeps its selection.
        if self.pointer.border() != BorderDragState::Idle {
            if self.picker.open.is_some() || self.completion_layout().is_some() {
                self.pointer.set_border(BorderDragState::Idle);
                return Redraw::Skipped;
            }
            let effect = self
                .pointer
                .handle_border_drag(PointerCx::new(&mut self.windows), pointer.position());
            return self.apply_pointer_effect(effect);
        }
        let PointerDragState::Dragging {
            window,
            buffer,
            anchor,
        } = self.pointer.drag()
        else {
            return Redraw::Skipped;
        };
        if self.picker.open.is_some() || self.completion_layout().is_some() {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        }
        let Some(area) = self.windows.layout().area(window) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        if self.windows.buffer(window) != Some(buffer)
            || !self
                .windows
                .layout()
                .regions()
                .iter()
                .any(|region| region.id == window && region.kind == RegionKind::Surface)
        {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        }
        let (source_area, panel) = self.source_area(window, area);
        if panel.is_some_and(|panel| {
            contains_cell(
                panel,
                Cell::new(pointer.position().column(), pointer.position().row()),
            )
        }) {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        }
        let Some(file) = self.buffers.get(buffer) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        let geometry = text_surface_geometry(source_area, file.text(), &self.env.settings.display);
        let text_top = geometry.content.y;
        let text_bottom = geometry.content.bottom();
        if geometry.content.is_empty() {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        }
        let scroll_down = pointer.position().row() >= text_bottom;
        let scroll_up = pointer.position().row() < text_top;
        if scroll_up || scroll_down {
            let limit = self.scroll_limit(window);
            let Some(file) = self.buffers.get(buffer) else {
                self.pointer.set_drag(PointerDragState::Idle);
                return Redraw::Skipped;
            };
            let Some(state) = self.windows.state_mut(window) else {
                self.pointer.set_drag(PointerDragState::Idle);
                return Redraw::Skipped;
            };
            let rows = usize::from(self.env.settings.mouse.scroll_rows);
            *state = if scroll_down {
                state.scrolled_down_to_last_page(
                    file.text(),
                    rows,
                    limit,
                    &self.env.settings.display,
                )
            } else {
                state.scrolled_up(file.text(), rows, limit, &self.env.settings.display)
            };
            self.pointer.scrolled = Some(PointerScrollTarget::Window(window));
            if window == self.windows.focused_window() {
                self.settle_pointer_move();
            }
        }
        let Some(file) = self.buffers.get(buffer) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        let gutter = geometry.gutter;
        let text_left = geometry
            .content
            .x
            .saturating_add(gutter)
            .min(geometry.content.right().saturating_sub(1));
        let column = pointer
            .position()
            .column()
            .clamp(text_left, geometry.content.right().saturating_sub(1));
        let row = pointer
            .position()
            .row()
            .clamp(text_top, text_bottom.saturating_sub(1));
        let cell = CellPosition::new(column, row);
        let Some(state) = self.windows.state(window) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        let Some(head) = source_at_cell(
            file.text(),
            source_area,
            &self.env.settings.display,
            usize::from(self.env.settings.indent.tab_width.get()),
            state.first_line(),
            state.left_column(),
            cell,
        ) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        let anchor_line = file.text().char_to_line(anchor).get();
        let anchor_column = file.text().char_to_column(anchor).get();
        let head_line = file.text().char_to_line(head).get();
        let head_column = file.text().char_to_column(head).get();
        let Some(state) = self.windows.state_mut(window) else {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        };
        self.editing
            .move_to(file.text(), state, anchor_line, anchor_column);
        self.editing.enter_mode(file.text(), state, Mode::Normal);
        self.editing.enter_mode(file.text(), state, Mode::Visual);
        self.editing
            .move_to(file.text(), state, head_line, head_column);
        self.sync_context();
        Redraw::Needed
    }

    pub(super) fn completion_layout(&self) -> Option<completion::CompletionMenuLayout> {
        let prompt = self.prompt.line.as_ref()?;
        let completion = prompt.completion.as_ref()?;
        completion_menu_layout(
            shell_areas(self.env.area, self.env.presentation).above_command_line(),
            completion,
            Some(&prompt.completion_viewport),
        )
    }

    fn pointer_overlays(&self) -> Vec<PointerOverlay<()>> {
        self.completion_layout()
            .map(|layout| PointerOverlay {
                id: (),
                area: layout.area,
                input: OverlayInput::Interactive,
            })
            .into_iter()
            .collect()
    }

    /// Settles the automatic indent after the pointer moved the cursor of the
    /// focused window.
    pub(super) fn settle_pointer_move(&mut self) {
        if self.editing.mode() == Mode::Insert {
            let outcome = self.edit(EditingState::leave_indent);
            self.report(outcome);
        }
    }
}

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

/// The disjoint borrows that a pointer gesture needs from the session.
pub(super) struct PointerCx<'a> {
    windows: &'a mut Windows,
}

impl<'a> PointerCx<'a> {
    pub(super) fn new(windows: &'a mut Windows) -> Self {
        Self { windows }
    }
}

/// What the session applies after a pointer gesture ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PointerEffect {
    /// The gesture changed nothing visible.
    None,
    /// The gesture changed the layout.
    Redraw,
}

impl PointerState {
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
    fn set_border(&mut self, border: BorderDragState) {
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
