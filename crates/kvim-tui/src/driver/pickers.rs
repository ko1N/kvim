//! The picker work of the editor driver: the walk, the search, and the preview.
//!
//! A walk and a preview read the filesystem, and a search runs `rg`, so none
//! of them runs on the event loop. See `docs/files.md`.

use kvim_runtime::{PublicationGate, RequestSlot, Runtime, RuntimeError, SubmitError};
use kvim_workspace::{PickerSlot, RIPGREP_PART_BYTES};

use super::super::picker::PickerFailure;
use super::super::session::{Redraw, Session};
use super::{EditorWork, PICKER_SLOT, PREVIEW_SLOT, WorkResult};

/// The picker requests that one loop iteration submits.
///
/// One transition produces at most one candidate request and one preview
/// request, so the bound covers every request that it can produce.
///
/// Anchor: slot count (D-022).
pub(super) const PICKER_DISPATCH_MAX: usize = 2;

/// Hands the queued picker work to the bounded worker and process services.
///
/// A workspace walk and a preview read are worker jobs. A ripgrep search is an
/// external command, so it reaches the process service instead. Both slots
/// cancel the request that a newer one replaces.
pub(super) fn submit_picker_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let mut redraw = Redraw::Skipped;
    for _ in 0..PICKER_DISPATCH_MAX {
        let Some(request) = editor.take_picker_request() else {
            return redraw;
        };
        let slot = request.slot();
        let handle = gate.begin(publication_slot(slot), &spawner.cancellation_root());
        let submitted = match request.into_search() {
            // The search streams its output, and the picker asks for each
            // further part while the user scrolls.
            Ok((command, mut stream)) => spawner
                .submit_streamed_process(handle, command, RIPGREP_PART_BYTES, move |part| {
                    EditorWork(WorkResult::Picker(stream.publish(part)))
                })
                .map(|demand| editor.attach_search_demand(demand)),
            Err(request) => spawner.submit_worker(handle, None, move |cancellation| {
                EditorWork(WorkResult::Picker(request.run(&cancellation)))
            }),
        };
        if let Err(error) = submitted {
            redraw = redraw.or(editor.abandon_picker_request(
                slot,
                match error {
                    SubmitError::Saturated(_) => PickerFailure::Saturated,
                    SubmitError::InvalidLimits | SubmitError::ShuttingDown => {
                        PickerFailure::Cancelled
                    }
                },
            ));
        }
    }
    debug_assert!(
        editor.take_picker_request().is_none(),
        "one transition produces fewer picker requests than the dispatch bound"
    );
    redraw
}

/// Returns the publication slot of one picker operation.
const fn publication_slot(slot: PickerSlot) -> RequestSlot {
    match slot {
        PickerSlot::Candidates => PICKER_SLOT,
        PickerSlot::Preview => PREVIEW_SLOT,
    }
}

/// Returns the typed picker failure of one runtime failure.
///
/// A command that cannot start is a normal state: the editor reports it and
/// stays usable without the search picker.
pub(super) const fn picker_failure(error: &RuntimeError) -> PickerFailure {
    match error {
        RuntimeError::Timeout => PickerFailure::Timeout,
        RuntimeError::ProcessSpawn(_) => PickerFailure::CommandMissing,
        RuntimeError::Cancelled
        | RuntimeError::WorkerFailure(_)
        | RuntimeError::ProcessRead(_)
        | RuntimeError::ProcessWrite(_)
        | RuntimeError::OutputLimit { .. } => PickerFailure::Cancelled,
    }
}
