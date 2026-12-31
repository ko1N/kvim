//! The `impl Session` part of the pointer unit: the entry points, the layers
//! above the text, and the applier of the pointer effects.
//!
//! The coordinator resolves the layer under the pointer, calls `PointerState`,
//! and applies each effect at once, in order, inside the same reduction
//! (D-039).

use std::num::NonZeroU16;
use std::time::Duration;

use kvim_input::Mode;
use kvim_terminal::{
    PointerAction, PointerButton, PointerEvent, PointerWheel, PointerWheelDirection,
};
use kvim_ui::{
    Cell, HitTarget, ListItem, OverlayInput, PointerOverlay, ScrollDirection, contains_cell,
    hit_test,
};

use super::super::confirm::dialog_pointer_event;
use super::super::pointer::{
    BorderDragState, PointerCx, PointerDragState, PointerEffect, PointerScrollTarget, PointerState,
    SidebarClickState,
};
use super::super::types::Redraw;
use super::super::{Session, effect::Step};
use crate::chrome::shell_areas;
use crate::completion::{self, completion_menu_layout};
use crate::picker::picker_areas;
use kvim_core::NotResident;

impl Session {
    /// Reads the facts that a pointer context takes by value.
    fn pointer_facts(&self) -> (bool, usize) {
        (
            self.source_presentation_is_active(),
            usize::try_from(self.sidebar.tree.view().first_line()).unwrap_or(usize::MAX),
        )
    }

    /// Applies what a pointer gesture decided.
    fn apply_pointer_effect(&mut self, effect: PointerEffect) -> Redraw {
        match effect {
            PointerEffect::None => Redraw::Skipped,
            PointerEffect::Redraw => Redraw::Needed,
            PointerEffect::Settle => {
                self.settle_pointer_move();
                Redraw::Needed
            }
            // The press steps need their own order, so `handle_pointer_click`
            // applies these two.
            PointerEffect::TreeRow(_) | PointerEffect::Focus(_) => Redraw::Skipped,
        }
    }

    pub(in crate::session) fn handle_pointer(
        &mut self,
        pointer: PointerEvent,
        now: Duration,
    ) -> Redraw {
        if self.confirmation.is_open() {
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

    /// Finds the layer under one cell.
    fn pointer_hit(&self, cell: Cell) -> HitTarget<()> {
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
        hit_test(&surfaces, &overlays, cell)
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
        match self.pointer_hit(cell) {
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
                let facts = self.pointer_facts();
                let cx = PointerCx {
                    windows: &mut self.windows,
                    buffers: &self.buffers,
                    editing: &mut self.editing,
                    env: &self.env,
                    presented: facts.0,
                    tree_first_line: facts.1,
                };
                match self.pointer.wheel_window(cx, window, rows, direction) {
                    Ok(step) => self.apply_pointer_step(step),
                    Err(NotResident) => self.out.not_resident(),
                }
            }
        }
    }

    /// Applies the effects of one step in order and returns its redraw.
    fn apply_pointer_step(&mut self, step: Step<PointerEffect>) -> Redraw {
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            redraw = redraw.or(self.apply_pointer_effect(effect));
        }
        redraw
    }

    fn handle_pointer_click(&mut self, pointer: PointerEvent, now: Duration) -> Redraw {
        let previous_sidebar_click = self.pointer.begin_press();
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

        let target = self.pointer_hit(cell);
        // A border lies inside a published region, so it takes the press before
        // that region. An interactive overlay still outranks it.
        if !matches!(target, HitTarget::Overlay(()))
            && self
                .pointer
                .begin_border_drag(&self.windows, pointer.position())
        {
            return Redraw::Skipped;
        }
        let facts = self.pointer_facts();
        match target {
            HitTarget::Overlay(()) | HitTarget::Chrome => Redraw::Skipped,
            HitTarget::Sidebar(sidebar) => {
                if Some(sidebar) != self.sidebar.region {
                    return Redraw::Skipped;
                }
                let cx = PointerCx {
                    windows: &mut self.windows,
                    buffers: &self.buffers,
                    editing: &mut self.editing,
                    env: &self.env,
                    presented: facts.0,
                    tree_first_line: facts.1,
                };
                let PointerEffect::TreeRow(row) = PointerState::press_sidebar(&cx, sidebar, cell)
                else {
                    return Redraw::Skipped;
                };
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
                let double = self.pointer.sidebar_pressed(
                    previous_sidebar_click,
                    path,
                    pointer.position(),
                    now,
                    self.env.settings.mouse.double_click_interval,
                );
                if double {
                    self.open_selected_entry()
                } else {
                    Redraw::Needed
                }
            }
            HitTarget::Surface(window) => {
                let cx = PointerCx {
                    windows: &mut self.windows,
                    buffers: &self.buffers,
                    editing: &mut self.editing,
                    env: &self.env,
                    presented: facts.0,
                    tree_first_line: facts.1,
                };
                let press = match PointerState::press_surface(&cx, window, pointer.position()) {
                    Ok(PointerEffect::Focus(press)) => press,
                    Ok(_) => return Redraw::Skipped,
                    Err(NotResident) => return self.out.not_resident(),
                };
                let focus_changed = self.windows.focused_region() != window;
                self.windows.focus_region(window);
                self.follow_focused_window();
                let cx = PointerCx {
                    windows: &mut self.windows,
                    buffers: &self.buffers,
                    editing: &mut self.editing,
                    env: &self.env,
                    presented: facts.0,
                    tree_first_line: facts.1,
                };
                match self.pointer.place_cursor(cx, press) {
                    Ok(true) => {}
                    Ok(false) => return Redraw::Skipped,
                    Err(NotResident) => return self.out.not_resident(),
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
            let facts = self.pointer_facts();
            let cx = PointerCx {
                windows: &mut self.windows,
                buffers: &self.buffers,
                editing: &mut self.editing,
                env: &self.env,
                presented: facts.0,
                tree_first_line: facts.1,
            };
            let effect = self.pointer.handle_border_drag(cx, pointer.position());
            return self.apply_pointer_effect(effect);
        }
        if !matches!(self.pointer.drag(), PointerDragState::Dragging { .. }) {
            return Redraw::Skipped;
        }
        if self.picker.open.is_some() || self.completion_layout().is_some() {
            self.pointer.set_drag(PointerDragState::Idle);
            return Redraw::Skipped;
        }
        let facts = self.pointer_facts();
        let cx = PointerCx {
            windows: &mut self.windows,
            buffers: &self.buffers,
            editing: &mut self.editing,
            env: &self.env,
            presented: facts.0,
            tree_first_line: facts.1,
        };
        let settle = match self.pointer.drag_scroll(cx, pointer.position()) {
            Ok(Some(settle)) => settle,
            Ok(None) => return Redraw::Skipped,
            Err(NotResident) => return self.out.not_resident(),
        };
        if settle {
            self.settle_pointer_move();
        }
        let cx = PointerCx {
            windows: &mut self.windows,
            buffers: &self.buffers,
            editing: &mut self.editing,
            env: &self.env,
            presented: facts.0,
            tree_first_line: facts.1,
        };
        match self.pointer.drag_select(cx, pointer.position()) {
            Ok(true) => {}
            Ok(false) => return Redraw::Skipped,
            Err(NotResident) => return self.out.not_resident(),
        }
        self.sync_context();
        Redraw::Needed
    }

    pub(in crate::session) fn completion_layout(&self) -> Option<completion::CompletionMenuLayout> {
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
    pub(in crate::session) fn settle_pointer_move(&mut self) {
        if self.editing.mode() == Mode::Insert {
            let outcome = self.edit(kvim_editor::EditingState::leave_indent);
            self.report(outcome);
        }
    }
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
