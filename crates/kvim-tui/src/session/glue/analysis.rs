//! The `impl Session` part of the syntax analysis: the host entry points that
//! hand the analysis jobs to the worker service and take their results, and
//! the jobs of the line engine.

use std::time::Duration;

use kvim_core::{BufferRevision, EditTransaction, TextBuffer};
use kvim_workspace::BufferId;

use crate::session::Session;
use crate::session::analysis::{AnalysisCx, AnalysisRequest, AnalysisResult};
use crate::session::large_file::LargeJob;
use crate::session::line_colors::LineColorResult;
use crate::session::types::Redraw;

/// Builds the analysis context of the active buffer from disjoint fields.
macro_rules! analysis_cx {
    ($session:ident) => {{
        let active = $session.active();
        AnalysisCx {
            buffers: &$session.buffers,
            active,
            shown: $session.visible_lines(active),
            picker: $session.picker.open.as_mut(),
            now: $session.out.clock,
            files: $session.env.settings.files,
        }
    }};
}

impl Session {
    /// Moves the reuse tree and the kept line states of one buffer over one
    /// applied transaction.
    ///
    /// See `AnalysisState::advance_syntax`.
    pub(in crate::session) fn advance_syntax(
        &mut self,
        buffer: BufferId,
        before: &TextBuffer,
        after: BufferRevision,
        applied: Option<&EditTransaction>,
    ) {
        self.analysis.advance_syntax(buffer, before, after, applied);
        let Some(text) = self.buffers.get(buffer).map(|file| file.text()) else {
            return;
        };
        let first = text.line_splices().iter().map(|splice| splice.first).min();
        if let Some(entry) = self.analysis.buffers.get_mut(&buffer) {
            entry
                .lines
                .edited(before.edit_revision(), text.edit_revision(), first);
        }
    }

    /// Returns the analysis job that the visible text needs, if any.
    ///
    /// The session never parses, so the event loop hands the job to the bounded
    /// worker service. [`Session::apply_analysis_result`] rejects an obsolete
    /// result. A text that no language adapter serves needs no job and renders
    /// plain text. An open picker covers the terminal, so its preview comes
    /// before the buffer below it. See `docs/language-services.md`.
    pub fn take_analysis_request(&mut self) -> Option<AnalysisRequest> {
        let mut cx = analysis_cx!(self);
        self.analysis.take_request(&mut cx)
    }

    /// Publishes one completed analysis behind the identity gate of its source.
    ///
    /// A result for an obsolete buffer version, and a result for a picker row
    /// that the reader already left, both change nothing and enter no cache. See
    /// `docs/responsiveness.md`.
    #[must_use]
    pub fn apply_analysis_result(&mut self, result: AnalysisResult) -> Redraw {
        let mut cx = analysis_cx!(self);
        self.analysis.apply_result(result, &mut cx, &mut self.out)
    }

    /// Reports that one analysis job was cancelled, or never started.
    ///
    /// The buffer keeps its previous spans, and the next transition asks for the
    /// job again.
    pub fn abandon_analysis_request(&mut self) {
        self.analysis.abandon();
    }

    /// Reports that one analysis job ended without a result, for example at
    /// its deadline.
    ///
    /// A second job of the same text would end the same way, so the session
    /// asks for none until the text changes.
    pub fn fail_analysis_request(&mut self) -> Redraw {
        let mut cx = analysis_cx!(self);
        self.analysis.fail(&mut cx)
    }

    /// Takes the line-engine job of the active buffer, while none runs.
    ///
    /// A large buffer, a whole file above the threshold, and a whole file
    /// whose first analysis is late take it (`docs/large-files.md`).
    pub(crate) fn take_line_color_job(&mut self) -> Option<LargeJob> {
        let access = self.large.access(self.active());
        let cx = analysis_cx!(self);
        let job = self.analysis.take_line_request(&cx, access)?;
        Some(LargeJob::Colors(Box::new(job)))
    }

    /// Publishes one line-engine result while its buffer keeps its revision.
    pub(in crate::session) fn apply_line_colors(&mut self, result: LineColorResult) -> Redraw {
        let cx = analysis_cx!(self);
        self.analysis.apply_line_result(result, &cx)
    }

    /// Returns the time at which the first analysis of the active buffer is
    /// late and the line engine colors it.
    pub(in crate::session) fn late_analysis_deadline(&self) -> Option<Duration> {
        let active = self.active();
        let cx = AnalysisCx {
            buffers: &self.buffers,
            active,
            shown: self.visible_lines(active),
            picker: None,
            now: self.out.clock,
            files: self.env.settings.files,
        };
        self.analysis.late_deadline(&cx)
    }
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
