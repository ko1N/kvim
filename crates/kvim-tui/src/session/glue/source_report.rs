//! The `impl Session` part of the reports of a host.
//!
//! A host names the file that it wrote and the label of its source. The
//! report acts as a burst of the watcher that names that one file, so the
//! check starts at once, and the next outside change of the file takes the
//! label. See `docs/changes.md`.

use std::path::Path;

use kvim_workspace::{BufferId, OpenError, ReloadOutcome};

use crate::session::Session;
use crate::session::source_reports::TakenReport;
use crate::session::types::{Redraw, RunState};
use crate::source_report::{
    SourceReport, SourceReportOutcome, SourceReportRefusal, SourceReportResult,
};

impl Session {
    /// Records one report of a host and checks its file at once.
    ///
    /// A file that a buffer holds starts the check of the loaded buffers,
    /// which accepts a buffer with unsaved changes and merges into it. A file
    /// that no buffer holds enters the change list with its label, and
    /// follow may open it.
    pub(crate) fn report_source_change(
        &mut self,
        report: SourceReport,
    ) -> Result<SourceReportOutcome, SourceReportRefusal> {
        if self.run != RunState::Running {
            return Err(SourceReportRefusal::NoEditor);
        }
        let path = self.env.root.as_path().join(report.path().as_path());
        let loaded = self.buffers.find_path(&path).is_some();
        self.source.reports.note(
            path.clone(),
            report.label().clone(),
            report.ranges().to_vec(),
        );
        self.note_reported_file(path);
        if loaded {
            self.start_watch_reload();
        }
        let redraw = self.advance_follow().or(Redraw::Needed);
        self.note_redraw(redraw);
        Ok(if loaded {
            SourceReportOutcome::Checking
        } else {
            SourceReportOutcome::Listed
        })
    }

    /// Takes the newest result of a report.
    pub(crate) fn take_source_report_result(&mut self) -> Option<SourceReportResult> {
        self.source.reports.take_result()
    }

    /// Takes the report that waits for the file of one buffer.
    pub(in crate::session) fn take_report(&mut self, buffer: BufferId) -> Option<TakenReport> {
        let path = self.buffers.get(buffer)?.path()?.to_path_buf();
        self.source.reports.take(&path)
    }

    /// Ends the report of one buffer when its check found no change to label.
    ///
    /// A file that changed during the read sends another burst, so its
    /// report keeps waiting.
    pub(in crate::session) fn settle_report(
        &mut self,
        buffer: BufferId,
        outcome: Result<&ReloadOutcome, &OpenError>,
    ) {
        let result = match outcome {
            // The lines of a growth arrive with the end of its load.
            Ok(
                ReloadOutcome::Followed(_)
                | ReloadOutcome::Merged(_)
                | ReloadOutcome::Unsettled
                | ReloadOutcome::Grown(_),
            ) => {
                return;
            }
            Ok(ReloadOutcome::Loaded(opened)) if opened.large.is_some() => {
                SourceReportResult::Reloaded
            }
            Ok(ReloadOutcome::Unchanged | ReloadOutcome::Loaded(_)) => {
                SourceReportResult::Unchanged
            }
            Ok(ReloadOutcome::Conflict | ReloadOutcome::Missing | ReloadOutcome::Untrusted)
            | Err(_) => SourceReportResult::Failed,
        };
        let Some(path) = self
            .buffers
            .get(buffer)
            .and_then(|file| file.path())
            .map(Path::to_path_buf)
        else {
            return;
        };
        self.source.reports.settle(&path, result);
    }
}

#[cfg(test)]
#[path = "source_report_tests.rs"]
mod tests;
