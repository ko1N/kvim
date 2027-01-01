//! The `impl Session` part of the source view: the host entry points, the
//! file requests, and the cursor and viewport that follow a presentation.

use std::sync::Arc;

use ratatui::layout::Rect;

use kvim_editor::ColumnLimit;
use kvim_ui::WindowId;
use kvim_workspace::{FilePath, FileRequest, LoadProgress, OpenRequest};

use crate::session::Session;
use crate::session::file_ops::PendingFile;
use crate::session::types::{Redraw, RunState};
use crate::source_presentation::{
    SourcePresentation, SourcePresentationRefusal, source_area, source_viewport_first_row,
};

impl Session {
    pub(in crate::session) fn source_area(
        &self,
        window: WindowId,
        area: Rect,
    ) -> (Rect, Option<Rect>) {
        source_area(
            area,
            window == self.windows.focused_region() && self.source_presentation_is_active(),
        )
    }

    pub(in crate::session) fn source_presentation_is_active(&self) -> bool {
        self.source.presentation_is_active(
            self.active_buffer()
                .target()
                .and_then(|target| target.relative_path()),
        )
    }

    pub(crate) fn present_source(
        &mut self,
        presentation: SourcePresentation,
    ) -> Result<Redraw, SourcePresentationRefusal> {
        if self.run != RunState::Running {
            return Err(SourcePresentationRefusal::NoEditor);
        }
        let requested = self.env.root.as_path().join(presentation.path().as_path());
        let active = self.active_buffer();
        if active.path() == Some(requested.as_path()) {
            if !presentation.fits(active.text().line_count()) {
                return Err(SourcePresentationRefusal::RangeOutsideBuffer);
            }
            self.install_source_presentation(presentation);
            return Ok(Redraw::Needed);
        }
        if active.is_modified() {
            return Err(SourcePresentationRefusal::DifferentDirtyBuffer);
        }
        if let Some(id) = self.buffers.find_path(&requested) {
            let Some(file) = self.buffers.get(id) else {
                debug_assert!(false, "the path lookup returns a loaded buffer");
                return Err(SourcePresentationRefusal::NoEditor);
            };
            if !presentation.fits(file.text().line_count()) {
                return Err(SourcePresentationRefusal::RangeOutsideBuffer);
            }
            let redraw = self.switch_to(id);
            self.install_source_presentation(presentation);
            return Ok(redraw.or(Redraw::Needed));
        }
        if self.files.activity.is_busy() {
            return Err(SourcePresentationRefusal::Busy);
        }
        let path = presentation.path().clone();
        let files = self.env.settings.files;
        let redraw = self.start_file_request(
            FileRequest::Open(OpenRequest {
                root: Arc::clone(&self.env.root),
                path: FilePath::Contained(path),
                files,
                state_directory: self.recovery.state_directory.clone(),
                recovery: self.recovery_lookup(),
                progress: LoadProgress::default(),
            }),
            PendingFile::SourcePresentation(presentation),
        );
        Ok(redraw)
    }

    pub(crate) fn next_source_annotation(&mut self) -> Result<Redraw, SourcePresentationRefusal> {
        let active = self.source_presentation_is_active();
        self.source.select_next(active)?;
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
        Ok(Redraw::Needed)
    }

    pub(crate) fn previous_source_annotation(
        &mut self,
    ) -> Result<Redraw, SourcePresentationRefusal> {
        let active = self.source_presentation_is_active();
        self.source.select_previous(active)?;
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
        Ok(Redraw::Needed)
    }

    pub(crate) fn clear_source_presentation(&mut self) -> Redraw {
        self.source.clear_presentation(&mut self.out)
    }

    pub(crate) fn source_presentation(&self) -> Option<&SourcePresentation> {
        self.source.presentation.as_ref()
    }

    pub(crate) fn take_source_presentation_result(
        &mut self,
    ) -> Option<Result<(), SourcePresentationRefusal>> {
        self.source.take_presentation_result()
    }

    pub(in crate::session) fn install_source_presentation(
        &mut self,
        presentation: SourcePresentation,
    ) {
        self.source.presentation = Some(presentation);
        self.reconcile_viewports(None);
        self.reveal_source_selection();
        self.note_redraw(Redraw::Needed);
    }

    /// Scrolls the focused window until the selected annotation reads well.
    ///
    /// The cursor moves to the first annotated line first, so the reconciled
    /// viewport already holds the current source height. The reveal then scrolls
    /// to the offset that [`source_viewport_first_row`] returns, which keeps
    /// context rows above the range instead of leaving it on the last row. The
    /// cursor returns to the first annotated line afterwards, because a scroll
    /// keeps its own cursor inside the scroll margin. See `docs/windows.md`.
    fn reveal_source_selection(&mut self) {
        if !self.source_presentation_is_active() {
            return;
        }
        let Some((first, last)) = self.source.selected_lines() else {
            return;
        };

        self.place_cursor(first, 0);
        self.reconcile_viewports(None);

        let window = self.windows.focused_window();
        let Some(state) = self.windows.state(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        let viewport = state.viewport();
        let rows = usize::from(viewport.height_rows().get());
        let total_rows = self.buffer().line_count();
        let target = source_viewport_first_row(first, last, total_rows, rows);
        let current = viewport.first_line();

        let Some(file) = self.buffers.get(self.active()) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        let scrolled = if target >= current {
            state.scrolled_down(
                file.text(),
                target - current,
                ColumnLimit::LastCharacter,
                &self.env.settings.display,
            )
        } else {
            state.scrolled_up(
                file.text(),
                current - target,
                ColumnLimit::LastCharacter,
                &self.env.settings.display,
            )
        };
        // Lines that are not resident keep the view where it is.
        let Ok(scrolled) = scrolled else {
            return;
        };
        *state = scrolled;
        self.place_cursor(first, 0);
    }
}

#[cfg(test)]
#[path = "source_view_tests.rs"]
mod tests;
