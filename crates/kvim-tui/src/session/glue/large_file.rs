//! The `impl Session` part of the large buffers: the open, the jobs of the
//! load and of the pages, and the command that waits for a load.

use std::collections::BTreeSet;

use kvim_core::{BufferRevision, LONG_LINE_CHARS, TextBuffer};
use kvim_ui::WindowId;
use kvim_workspace::{BufferId, IndexOutcome, LargeFile, page_index_path, undo_file_path};

use crate::session::Session;
use crate::session::large_file::{
    LARGE_FILE_NOTE, LargeJob, LargeResult, LargeSlot, LoadEnd, PinKey, ReadPages,
};
use crate::session::messages::MessageLevel;
use crate::session::residency::EditRequest;
use crate::session::types::Redraw;

/// The message of a load that `Ctrl-C` stopped.
pub(crate) const LOAD_STOPPED_NOTE: &str =
    "the load was stopped; the loaded part of the file is read-only";

/// The message of a command whose window lost the focus while it waited.
const LOAD_WAIT_DROPPED_NOTE: &str =
    "the focus moved while the command waited for the load; the command was dropped";

impl Session {
    /// Records the file side of one large buffer that just opened, and shows
    /// the notice that names the features that are off.
    pub(super) fn adopt_large_file(&mut self, buffer: BufferId, name: &str, file: LargeFile) {
        let size = file.total_bytes;
        self.set_message(
            format!("\"{name}\" {size}B, {LARGE_FILE_NOTE}"),
            MessageLevel::Info,
        );
        // A load that ended early replaces the notice with its cause.
        self.install_large_file(buffer, file);
    }

    /// Records the file side of one large buffer behind its open or reload.
    pub(super) fn install_large_file(&mut self, buffer: BufferId, file: LargeFile) {
        let store = self
            .recovery
            .state_directory
            .as_ref()
            .zip(self.buffers.get(buffer).and_then(|file| file.path()))
            .map(|(state, path)| page_index_path(state, path));
        let undo = self
            .recovery
            .state_directory
            .as_ref()
            .filter(|_| self.env.settings.files.undo_file)
            .zip(self.buffers.get(buffer).and_then(|file| file.target()))
            .map(|(state, target)| undo_file_path(state, target));
        let end = file.end;
        self.large.insert(buffer, file, store, undo);
        self.record_large_open(buffer);
        if let Some(outcome) = end {
            self.report_load_end(outcome);
        }
    }

    /// Gives one buffer the undo history that a worker read from its undo
    /// file at the end of the load, while no edit changed the buffer.
    fn adopt_undo_history(&mut self, buffer: BufferId, revision: BufferRevision, text: TextBuffer) {
        let Some(file) = self.buffers.get_mut(buffer) else {
            return;
        };
        if file.is_modified() || file.text().edit_revision() != revision {
            return;
        }
        let mut text = text;
        self.large.take_worker_text(buffer, &mut text);
        *file.text_mut() = text;
    }

    /// Reports a load that ended in front of the end of its file.
    fn report_load_end(&mut self, outcome: IndexOutcome) {
        let cause = match outcome {
            IndexOutcome::Complete { .. } => return,
            IndexOutcome::NotUtf8 { offset } => {
                format!("the file is not UTF-8 text at byte {}", offset.get())
            }
            IndexOutcome::Shrunk { .. } => "the file became shorter during its load".to_owned(),
            IndexOutcome::Changed => "the file changed during its load".to_owned(),
            IndexOutcome::Cancelled => "the load was stopped".to_owned(),
            IndexOutcome::Io(kind) => format!("the file could not be read: {kind}"),
        };
        self.set_message(
            format!("{cause}; the loaded part is read-only"),
            MessageLevel::Warning,
        );
    }

    /// Takes the next part of an index pass for a worker, while none runs.
    pub(crate) fn take_large_index_job(&mut self) -> Option<LargeJob> {
        let buffers = &self.buffers;
        let job = self
            .large
            .take_index_job(|buffer| Some(buffers.get(buffer)?.text().clone()))?;
        Some(LargeJob::Index(Box::new(job)))
    }

    /// Takes the read of the pages that a window shows and the cache does not
    /// hold, while no such read runs.
    ///
    /// A command moves its view only with its pages. Every other move of a
    /// view comes here: the rows without a page show no text until the read
    /// returns. No frame reads the file.
    pub(crate) fn take_large_pin_job(&mut self) -> Option<LargeJob> {
        // The text read of a host shares the slot of the page reads.
        if self.host_texts.runs() {
            return None;
        }
        // A restore shares the slot too, and it goes first.
        if let Some(job) = self.take_large_restore_job() {
            return Some(job);
        }
        if !self.large.page_read_runs()
            && let Some(job) = self.take_host_text_job()
        {
            return Some(job);
        }
        let shown: BTreeSet<BufferId> = self
            .windows
            .window_ids()
            .into_iter()
            .filter_map(|window| self.windows.buffer(window))
            .collect();
        for buffer in shown {
            let Some(file) = self.buffers.get(buffer) else {
                continue;
            };
            let text = file.text();
            let Some(paged) = text.paged_text() else {
                continue;
            };
            if self.large.holds_old_files(buffer) {
                // The last step that named an old file can have left the history.
                self.large.keep_files(buffer, &paged.file_numbers());
            }
            let lines = self.visible_text(buffer);
            // The last line of a running load waits for the load, not for a page.
            let readable = text.line_count() - usize::from(paged.is_loading());
            let resident = lines.iter().all(|visible| {
                (visible.lines.start..visible.lines.end.min(readable)).all(|line| {
                    text.line_index(line).is_ok_and(|line| {
                        paged.line_len_chars(line).is_ok_and(|len| {
                            len <= LONG_LINE_CHARS
                                || paged.line_part(line, visible.columns.clone()).is_ok()
                        })
                    })
                })
            });
            if resident {
                continue;
            }
            if let Some(job) = self.large.take_pin_job(buffer, text, lines) {
                return Some(LargeJob::Pins(Box::new(job)));
            }
        }
        None
    }

    /// Applies the result of one job of a large buffer.
    pub(crate) fn apply_large_result(&mut self, result: LargeResult) -> Redraw {
        match result {
            LargeResult::Pins { key, pages } => self.apply_pins(key, pages.is_some(), pages),
            LargeResult::Colors(result) => self.apply_line_colors(*result),
            LargeResult::Restore(result) => self.apply_large_restore(*result),
            LargeResult::HostText(result) => self.apply_host_text(*result),
            LargeResult::Index {
                buffer,
                generation,
                chunk,
                restored,
            } => {
                if !self.large.finish_index_job(buffer) {
                    return Redraw::Skipped;
                }
                let Some(paged) = self
                    .buffers
                    .get_mut(buffer)
                    .and_then(|file| file.text_mut().paged_text_mut())
                    .filter(|paged| paged.revision().generation() == generation)
                else {
                    return Redraw::Skipped;
                };
                // The batches of one pass ascend, so each one fits the index.
                let fits = chunk.batches.iter().all(|batch| {
                    paged
                        .extend_index(batch.first, batch.summaries.iter().copied())
                        .is_ok()
                });
                debug_assert!(fits, "a part starts at the end of the index of its request");
                match self.large.record_load(buffer, &chunk) {
                    LoadEnd::Running => {}
                    LoadEnd::Complete => {
                        paged.finish_load();
                        self.finish_large_growth(buffer, &chunk);
                        if let Some((revision, text)) = restored {
                            self.adopt_undo_history(buffer, revision, *text);
                        }
                    }
                    LoadEnd::Stopped(outcome) => {
                        paged.finish_load();
                        self.report_load_end(outcome);
                    }
                }
                self.resume_load_wait(buffer).or(Redraw::Needed)
            }
        }
    }

    fn apply_pins(&mut self, key: PinKey, read: bool, pages: Option<ReadPages>) -> Redraw {
        let known = self.large.apply_pins(key, pages);
        if known && !read {
            // A page that is shorter or holds other bytes gives a typed
            // result and no text. The check names what happened to the file.
            self.start_watch_reload();
        }
        if known && read {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Ends a job of a large buffer whose worker gave no result.
    pub(crate) fn abandon_large_job(&mut self, slot: LargeSlot) -> Redraw {
        match slot {
            LargeSlot::Index => self.large.abandon_index_job(),
            LargeSlot::Pages => {
                self.large.abandon_pin_job();
                self.abandon_host_text();
            }
            LargeSlot::Colors => self.analysis.abandon_line_request(),
        }
        Redraw::Skipped
    }

    /// Makes one command wait for the load of its buffer. Later input waits
    /// behind it (D-017).
    pub(super) fn wait_for_load(
        &mut self,
        buffer: BufferId,
        window: WindowId,
        request: EditRequest,
        run: u8,
    ) {
        let pages = self
            .buffers
            .get(buffer)
            .and_then(|file| file.text().paged_text())
            .map_or(0, |paged| paged.index().page_count());
        self.large
            .wait_for_load(buffer, window, request, run, pages);
    }

    /// Runs the command that waits for the load of `buffer` again, when the
    /// buffer grew or its load ended.
    pub(super) fn resume_load_wait(&mut self, buffer: BufferId) -> Redraw {
        let pages = self
            .buffers
            .get(buffer)
            .and_then(|file| file.text().paged_text())
            .filter(|paged| paged.is_loading())
            .map(|paged| paged.index().page_count());
        let Some(wait) = self.large.take_ready_wait(buffer, pages) else {
            return Redraw::Skipped;
        };
        if self.active() != wait.buffer || self.windows.focused_window() != wait.window {
            self.drop_held_input();
            self.set_message(LOAD_WAIT_DROPPED_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        self.run_request_again(wait.request, wait.run)
            .or(Redraw::Needed)
    }

    /// Stops the load of the active buffer, as `Ctrl-C` without a waiting
    /// command does. The loaded part stays as a read-only buffer.
    pub(in crate::session) fn stop_active_load(&mut self) -> bool {
        let buffer = self.active();
        if !self.large.stop_load(buffer) {
            return false;
        }
        if let Some(paged) = self
            .buffers
            .get_mut(buffer)
            .and_then(|file| file.text_mut().paged_text_mut())
        {
            paged.finish_load();
        }
        self.set_message(LOAD_STOPPED_NOTE, MessageLevel::Info);
        true
    }

    /// Forgets the file side of one buffer that closed. A closed buffer ends
    /// its load: the next part never starts, and a result applies nothing.
    pub(in crate::session) fn forget_large_file(&mut self, buffer: BufferId) {
        self.large.remove(buffer);
        self.forget_large_restore(buffer);
    }
}

#[cfg(test)]
#[path = "large_file_tests.rs"]
pub(in crate::session) mod tests;
