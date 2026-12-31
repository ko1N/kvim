//! The source presentation and the source reports of the session.
//!
//! A host presents ranges of one file with annotations, or names the source
//! of a change. See `docs/embedding.md` and `docs/changes.md`.

use kvim_path::WorktreeRelativePath;

use super::out::Sinks;
use super::source_reports::SourceReports;
use super::types::Redraw;
use crate::source_presentation::{SourcePresentation, SourcePresentationRefusal};

/// The source presentation and the reports that a host installed.
pub(super) struct SourceView {
    /// The optional generic source presentation over the active file.
    pub(super) presentation: Option<SourcePresentation>,
    /// The newest completed asynchronous presentation outcome.
    pub(super) presentation_result: Option<Result<(), SourcePresentationRefusal>>,
    /// The reports of a host that wait for the check of their file.
    pub(super) reports: SourceReports,
}

impl SourceView {
    /// Creates the view of an editor that shows no host source state.
    pub(super) fn new() -> Self {
        Self {
            presentation: None,
            presentation_result: None,
            reports: SourceReports::default(),
        }
    }

    /// Reports whether the presentation names the file at `active`.
    pub(super) fn presentation_is_active(&self, active: Option<&WorktreeRelativePath>) -> bool {
        self.presentation
            .as_ref()
            .is_some_and(|presentation| active == Some(presentation.path()))
    }

    /// Takes the newest completed presentation outcome.
    pub(super) fn take_presentation_result(
        &mut self,
    ) -> Option<Result<(), SourcePresentationRefusal>> {
        self.presentation_result.take()
    }

    /// Drops the presentation.
    pub(super) fn clear_presentation(&mut self, out: &mut Sinks) -> Redraw {
        let redraw = if self.presentation.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        };
        out.redraw(redraw);
        redraw
    }

    /// Selects the next annotation of the presentation that `active` shows.
    pub(super) fn select_next(&mut self, active: bool) -> Result<(), SourcePresentationRefusal> {
        self.selectable(active)?.select_next()
    }

    /// Selects the previous annotation of the presentation that `active` shows.
    pub(super) fn select_previous(
        &mut self,
        active: bool,
    ) -> Result<(), SourcePresentationRefusal> {
        self.selectable(active)?.select_previous()
    }

    fn selectable(
        &mut self,
        active: bool,
    ) -> Result<&mut SourcePresentation, SourcePresentationRefusal> {
        if !active {
            return Err(if self.presentation.is_some() {
                SourcePresentationRefusal::WrongFile
            } else {
                SourcePresentationRefusal::NoPresentation
            });
        }
        let Some(presentation) = self.presentation.as_mut() else {
            unreachable!("the active presentation check found presentation state");
        };
        Ok(presentation)
    }

    /// Returns the first and last line of the selected annotation.
    pub(super) fn selected_lines(&self) -> Option<(usize, usize)> {
        self.presentation.as_ref().map(|presentation| {
            let selected = presentation.selected();
            (selected.first_line(), selected.last_line())
        })
    }
}

#[cfg(test)]
#[path = "source_view_tests.rs"]
mod tests;
