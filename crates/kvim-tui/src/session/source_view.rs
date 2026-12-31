//! The source presentation and the source change emphasis of the session.
//!
//! A host presents ranges of one file with annotations, or marks the lines
//! that a change touched. See `docs/embedding.md`.

use kvim_path::WorktreeRelativePath;

use super::out::Sinks;
use super::types::Redraw;
use crate::source_change_emphasis::{
    SourceChangeEmphasis, SourceChangeEmphasisRefusal, SourceChangeGeneration,
};
use crate::source_presentation::{SourcePresentation, SourcePresentationRefusal};

/// The source presentation and the change emphasis that a host installed.
pub(super) struct SourceView {
    /// Optional settled-change emphasis over the active file.
    pub(super) change_emphasis: Option<SourceChangeEmphasis>,
    /// Non-reusing identity of the newest emphasis request or invalidation.
    pub(super) change_generation: SourceChangeGeneration,
    /// The newest completed asynchronous emphasis outcome.
    pub(super) change_result: Option<Result<(), SourceChangeEmphasisRefusal>>,
    /// The optional generic source presentation over the active file.
    pub(super) presentation: Option<SourcePresentation>,
    /// The newest completed asynchronous presentation outcome.
    pub(super) presentation_result: Option<Result<(), SourcePresentationRefusal>>,
}

impl SourceView {
    /// Creates the view of an editor that shows no host source state.
    pub(super) fn new() -> Self {
        Self {
            change_emphasis: None,
            change_generation: SourceChangeGeneration::new(),
            change_result: None,
            presentation: None,
            presentation_result: None,
        }
    }

    /// Reports whether the presentation names the file at `active`.
    pub(super) fn presentation_is_active(&self, active: Option<&WorktreeRelativePath>) -> bool {
        self.presentation
            .as_ref()
            .is_some_and(|presentation| active == Some(presentation.path()))
    }

    /// Allocates the identity of one emphasis request.
    pub(super) fn allocate_generation(&mut self) -> Result<u64, SourceChangeEmphasisRefusal> {
        self.change_generation.allocate()
    }

    /// Takes the newest completed emphasis outcome.
    pub(super) fn take_change_result(&mut self) -> Option<Result<(), SourceChangeEmphasisRefusal>> {
        self.change_result.take()
    }

    /// Takes the newest completed presentation outcome.
    pub(super) fn take_presentation_result(
        &mut self,
    ) -> Option<Result<(), SourcePresentationRefusal>> {
        self.presentation_result.take()
    }

    /// Drops the emphasis and invalidates every pending request.
    pub(super) fn clear_emphasis(&mut self, out: &mut Sinks) -> Redraw {
        self.change_generation.invalidate();
        let redraw = if self.change_emphasis.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        };
        out.redraw(redraw);
        redraw
    }

    /// Installs the emphasis and returns the line that the cursor reveals.
    pub(super) fn install_emphasis(&mut self, emphasis: SourceChangeEmphasis) -> usize {
        let first = emphasis.ranges()[0].first_line();
        self.change_emphasis = Some(emphasis);
        first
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
