//! The large buffers of the editor driver: the parts of an index pass and the
//! reads of the pages that a window shows run on workers. See
//! `docs/large-files.md`.

use kvim_runtime::{PublicationGate, RequestSlot, Runtime};

use super::super::session::{LargeJob, Redraw, Session};
use super::slots::{LARGE_INDEX_SLOT, LARGE_PAGE_SLOT, LINE_COLOR_SLOT};
use super::{EditorWork, WorkResult};

/// Hands the queued jobs of the large buffers to the bounded worker service.
///
/// The index and the pages read a file, and the line colors parse, so none of
/// them runs on this loop. Neither has a
/// deadline: a closed buffer and `Ctrl-C` end a load (D-023). A refused
/// submission frees the job, and the next pass of the loop asks again.
pub(super) fn submit_large_work(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
) -> Redraw {
    let index = editor.take_large_index_job();
    submit(editor, spawner, gate, LARGE_INDEX_SLOT, index);
    let pages = editor.take_large_pin_job();
    submit(editor, spawner, gate, LARGE_PAGE_SLOT, pages);
    let colors = editor.take_line_color_job();
    submit(editor, spawner, gate, LINE_COLOR_SLOT, colors);
    Redraw::Skipped
}

fn submit(
    editor: &mut Session,
    spawner: &Runtime<EditorWork>,
    gate: &PublicationGate,
    slot: RequestSlot,
    job: Option<LargeJob>,
) {
    let Some(job) = job else {
        return;
    };
    let kind = job.slot();
    let handle = gate.begin(slot, &spawner.cancellation_root());
    let submitted = spawner.submit_worker(handle, None, move |cancellation| {
        EditorWork(WorkResult::Large(Box::new(job.run(&cancellation))))
    });
    if submitted.is_err() {
        let _ = editor.abandon_large_job(kind);
    }
}
