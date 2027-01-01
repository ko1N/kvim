//! The `impl Session` part of the commit marks.

use std::path::Path;

use kvim_workspace::GitHead;

use super::super::commit_marks::{
    CommitDifferenceJob, CommitDifferenceResult, CommitTextJob, CommitTextResult, ReplacedJobs,
    ScanContext,
};
use super::super::whole_text::worker_text;
use super::super::{Redraw, Session};

impl Session {
    /// Takes the running jobs that a newer request or a closed buffer replaced.
    pub(crate) fn take_replaced_commit_jobs(&mut self) -> ReplacedJobs {
        self.commit.take_replaced(&self.buffers)
    }

    /// Takes the read of one committed text that the process service runs.
    ///
    /// The setting `changes.commit_marks` off reads no committed text, so no
    /// buffer gets a mark.
    pub(crate) fn take_commit_text_job(&mut self) -> Option<CommitTextJob> {
        if !self.env.settings.changes.commit_marks {
            return None;
        }
        let tree = &self.sidebar.tree;
        let status = |path: &Path| tree.git_state(path);
        let text_bytes_max =
            usize::try_from(self.env.settings.files.large_file_bytes).unwrap_or(usize::MAX);
        self.commit.take_text_job(&ScanContext {
            buffers: &self.buffers,
            root: &self.env.root,
            status: &status,
            text_bytes_max,
        })
    }

    /// Takes the difference of one buffer revision that a worker runs.
    pub(crate) fn take_commit_difference_job(&mut self) -> Option<CommitDifferenceJob> {
        if !self.env.settings.changes.commit_marks {
            return None;
        }
        let large = &self.large;
        self.commit
            .take_difference_job(&self.buffers)
            .map(|job| job.with_worker_text(|buffer, text| worker_text(large, buffer, text)))
    }

    /// Applies one committed text.
    pub(crate) fn apply_commit_text(&mut self, result: CommitTextResult) -> Redraw {
        shown(self.commit.apply_text(result, &self.buffers))
    }

    /// Records that the read of a committed text gave no result.
    pub(crate) fn abandon_commit_text(&mut self) {
        self.commit.abandon_text();
    }

    /// Applies the marks of one buffer revision.
    pub(crate) fn apply_commit_difference(&mut self, result: CommitDifferenceResult) -> Redraw {
        shown(self.commit.apply_difference(result, &self.buffers))
    }

    /// Records that the difference of a buffer revision gave no result.
    pub(crate) fn abandon_commit_difference(&mut self) {
        self.commit.abandon_difference();
    }

    /// Records the commit of `HEAD` that a published status snapshot named.
    pub(in crate::session) fn set_commit_head(&mut self, head: Option<&GitHead>) {
        self.commit.set_head(head);
    }
}

/// Returns the redraw of a change that shows or does not show.
const fn shown(changed: bool) -> Redraw {
    if changed {
        Redraw::Needed
    } else {
        Redraw::Skipped
    }
}

#[cfg(test)]
#[path = "commit_marks_tests.rs"]
mod tests;
