//! The `impl Session` part of the syntax analysis: the host entry points that
//! hand the analysis jobs to the worker service and take their results.

use kvim_core::{BufferRevision, EditTransaction, TextBuffer};
use kvim_workspace::BufferId;

use crate::session::Session;
use crate::session::analysis::{AnalysisCx, AnalysisRequest, AnalysisResult};
use crate::session::types::Redraw;

impl Session {
    /// Moves the reuse tree of one buffer over one applied transaction.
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
    }

    /// Returns the analysis job that the visible text needs, if any.
    ///
    /// The session never parses, so the event loop hands the job to the bounded
    /// worker service. [`Session::apply_analysis_result`] rejects an obsolete
    /// result. A text that no language adapter serves needs no job and renders
    /// plain text. An open picker covers the terminal, so its preview comes
    /// before the buffer below it. See `docs/language-services.md`.
    pub fn take_analysis_request(&mut self) -> Option<AnalysisRequest> {
        let active = self.active();
        let mut cx = AnalysisCx {
            buffers: &self.buffers,
            active,
            shown: self.visible_lines(active),
            picker: self.picker.open.as_mut(),
        };
        self.analysis.take_request(&mut cx)
    }

    /// Publishes one completed analysis behind the identity gate of its source.
    ///
    /// A result for an obsolete buffer version, and a result for a picker row
    /// that the reader already left, both change nothing and enter no cache. See
    /// `docs/responsiveness.md`.
    #[must_use]
    pub fn apply_analysis_result(&mut self, result: AnalysisResult) -> Redraw {
        let active = self.active();
        let mut cx = AnalysisCx {
            buffers: &self.buffers,
            active,
            shown: self.visible_lines(active),
            picker: self.picker.open.as_mut(),
        };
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
        let active = self.active();
        let mut cx = AnalysisCx {
            buffers: &self.buffers,
            active,
            shown: self.visible_lines(active),
            picker: self.picker.open.as_mut(),
        };
        self.analysis.fail(&mut cx)
    }
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
