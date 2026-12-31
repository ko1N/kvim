//! The reports of a host that wait for the check of their file.
//!
//! A report names a path and the label of its source. The next outside
//! change of that file takes the label, and a check that the report started
//! and that found no change ends it. See `docs/changes.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::source_report::{SourceChangeRange, SourceReportResult};

/// The label and the ranges of one report that an outside change takes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TakenReport {
    /// The label of the source.
    pub(super) label: Arc<str>,
    /// The ranges of the host, empty when it named none.
    pub(super) ranges: Vec<SourceChangeRange>,
}

/// One report that waits for its file.
#[derive(Clone, Debug, Eq, PartialEq)]
struct WaitingReport {
    taken: TakenReport,
    /// Whether a check started after the report.
    checking: bool,
}

/// The waiting reports, one for each path at most, and the newest result.
///
/// A newer report of the same path replaces the older one, so the paths of
/// the workspace bound the map (D-022).
#[derive(Debug, Default)]
pub(super) struct SourceReports {
    waiting: BTreeMap<PathBuf, WaitingReport>,
    result: Option<SourceReportResult>,
}

impl SourceReports {
    /// Records one report of `path`, which replaces an older one.
    pub(super) fn note(&mut self, path: PathBuf, label: Arc<str>, ranges: Vec<SourceChangeRange>) {
        let taken = TakenReport { label, ranges };
        self.waiting.insert(
            path,
            WaitingReport {
                taken,
                checking: false,
            },
        );
    }

    /// Records that a check of every loaded buffer started.
    pub(super) fn checks_started(&mut self) {
        for report in self.waiting.values_mut() {
            report.checking = true;
        }
    }

    /// Takes the report of `path` for the outside change that it names.
    pub(super) fn take(&mut self, path: &Path) -> Option<TakenReport> {
        let report = self.waiting.remove(path)?;
        self.result = Some(SourceReportResult::Labelled);
        Some(report.taken)
    }

    /// Ends the report of `path` when a check that started after it found
    /// no change to label.
    pub(super) fn settle(&mut self, path: &Path, result: SourceReportResult) {
        if self.waiting.get(path).is_some_and(|report| report.checking) {
            self.waiting.remove(path);
            self.result = Some(result);
        }
    }

    /// Returns the label that waits for `path`.
    pub(super) fn label(&self, path: &Path) -> Option<&str> {
        self.waiting.get(path).map(|report| &*report.taken.label)
    }

    /// Takes the newest result.
    pub(super) fn take_result(&mut self) -> Option<SourceReportResult> {
        self.result.take()
    }
}

#[cfg(test)]
#[path = "source_reports_tests.rs"]
mod tests;
