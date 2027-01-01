//! The far commands of the editor driver: a command that reached text that is
//! not resident runs on a worker. See `docs/large-files.md`.

use kvim_runtime::{PublicationGate, Runtime};

use super::super::session::{Redraw, Session};
use super::slots::FAR_COMMAND_SLOT;
use super::{EditorWork, WorkResult};

/// Hands the queued far command to the bounded worker service.
///
/// The command reads text that the event loop does not hold, so it never runs
/// on this loop. It has no deadline: the user ends it with `Ctrl-C` (D-023). A
/// refused submission ends the wait, and the command changed nothing.
pub(super) fn submit_far_command(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let Some(job) = editor.take_far_command_job() else {
        return Redraw::Skipped;
    };
    let handle = gate.begin(FAR_COMMAND_SLOT, &spawner.cancellation_root());
    let submitted = spawner.submit_worker(handle, None, move |cancellation| {
        EditorWork(WorkResult::FarCommand(Box::new(job.run(&cancellation))))
    });
    if submitted.is_err() {
        return editor.abandon_far_command();
    }
    Redraw::Skipped
}
