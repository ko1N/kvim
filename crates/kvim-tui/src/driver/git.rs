//! The Git work of the editor driver: the status read and the commit marks.
//!
//! Each command reads the repository and each difference compares a buffer
//! with its committed text, so neither runs on the event loop. See
//! `docs/git.md` and `docs/changes.md`.

use std::io;

use kvim_runtime::{PublicationGate, Runtime, RuntimeError};
use kvim_workspace::{GitStatusFailure, GitUnavailable};

use super::super::session::{Redraw, Session};
use super::slots::{COMMIT_DIFFERENCE_SLOT, COMMIT_TEXT_SLOT, GIT_SLOT};
use super::{EditorWork, WorkResult};

/// Hands the queued Git status read to the bounded process service.
///
/// The command reads the repository, so it never runs on this loop. A refused
/// submission returns to the session as a typed failure, which keeps the marks
/// of the last successful read. See `docs/git.md`.
pub(super) fn submit_git_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(request) = editor.take_git_request() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(GIT_SLOT, &spawner.cancellation_root());
    let command = request.command();
    let submitted = spawner.submit_process(handle, command, move |output| {
        EditorWork(WorkResult::Git(request.publish(&output)))
    });
    if submitted.is_err() {
        return editor.apply_git_result(Err(GitStatusFailure::Unavailable(
            GitUnavailable::Submission,
        )));
    }
    Redraw::Skipped
}

/// Returns the typed Git failure of one runtime failure.
///
/// A command that cannot start is a normal state: the editor names it once and
/// stays usable without the repository state.
pub(super) fn git_failure(error: &RuntimeError) -> GitStatusFailure {
    match error {
        RuntimeError::ProcessSpawn(source) if source.kind() == io::ErrorKind::NotFound => {
            GitStatusFailure::CommandMissing
        }
        RuntimeError::ProcessSpawn(_) => GitStatusFailure::Unavailable(GitUnavailable::Spawn),
        RuntimeError::Cancelled => GitStatusFailure::Unavailable(GitUnavailable::Cancelled),
        RuntimeError::Timeout => GitStatusFailure::Unavailable(GitUnavailable::Timeout),
        RuntimeError::WorkerFailure(_) => GitStatusFailure::Unavailable(GitUnavailable::Worker),
        RuntimeError::ProcessRead(_) | RuntimeError::ProcessWrite(_) => {
            GitStatusFailure::Unavailable(GitUnavailable::ProcessIo)
        }
        RuntimeError::OutputLimit { .. } => {
            GitStatusFailure::Unavailable(GitUnavailable::OutputLimit)
        }
    }
}

/// Hands the queued jobs of the commit marks to the bounded services.
///
/// The read of a committed text is a process, and the difference is a worker
/// job. A newer request or a closed buffer cancels the job that it replaced. A refused submission leaves the buffer without new marks, and the
/// next transition asks again.
pub(super) fn submit_commit_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    // A replaced job stops at once, and its result never publishes.
    let replaced = editor.take_replaced_commit_jobs();
    if replaced.text {
        gate.cancel_slot(COMMIT_TEXT_SLOT);
    }
    if replaced.difference {
        gate.cancel_slot(COMMIT_DIFFERENCE_SLOT);
    }
    if let Some(job) = editor.take_commit_text_job() {
        let handle = gate.begin(COMMIT_TEXT_SLOT, &spawner.cancellation_root());
        let command = job.command();
        let submitted = spawner.submit_process(handle, command, move |output| {
            EditorWork(WorkResult::CommitText(job.publish(&output)))
        });
        if submitted.is_err() {
            editor.abandon_commit_text();
        }
    }
    if let Some(job) = editor.take_commit_difference_job() {
        let handle = gate.begin(COMMIT_DIFFERENCE_SLOT, &spawner.cancellation_root());
        let submitted = spawner.submit_worker(handle, None, move |cancellation| {
            EditorWork(WorkResult::CommitDifference(job.run(&cancellation)))
        });
        if submitted.is_err() {
            editor.abandon_commit_difference();
        }
    }
    Redraw::Skipped
}
