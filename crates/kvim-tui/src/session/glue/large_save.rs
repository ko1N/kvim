//! The `impl Session` part of the save of a large buffer.
//!
//! The file lane streams the pieces of the text into a staged file and
//! renames it. The buffer then reads the new file, and the older undo steps
//! read the file in front of the save (`docs/large-files.md`, Saving).

use kvim_workspace::{
    BufferId, FileRequest, LargeSave, LargeSaved, LoadProgress, SaveApplyOutcome,
};

use crate::session::Session;
use crate::session::large_file::{LARGE_HISTORY_NOTE, LARGE_STALE_NOTE, LoadState};

impl Session {
    /// Reports whether a save can write the text of one buffer.
    ///
    /// A whole file always can. A large buffer can when it holds its complete
    /// file: a save of a part would shorten the file.
    pub(super) fn large_buffer_saves(&self, buffer: BufferId) -> bool {
        match self.large.load(buffer) {
            None => true,
            Some(load) => load == LoadState::Complete && !self.large.is_read_only(buffer),
        }
    }

    /// Returns the file side of the save of one large buffer.
    pub(super) fn large_save(&self, buffer: BufferId) -> Option<LargeSave> {
        let paged = self.buffers.get(buffer)?.text().paged_text()?;
        Some(LargeSave {
            file: self.large.file(buffer, paged.file_number())?,
            view: self.visible_text(buffer),
            progress: LoadProgress::default(),
        })
    }

    /// Records the streamed save that starts, so its notice shows a percent.
    pub(super) fn note_large_save(&mut self, buffer: BufferId, request: &FileRequest) {
        let large = match request {
            FileRequest::Save(request) => request.large.as_ref(),
            FileRequest::SaveAs(request) => request.large.as_ref(),
            FileRequest::Open(_) | FileRequest::Reload(_) => None,
        };
        if let Some(large) = large {
            self.large.start_save(buffer, large.progress.clone());
        }
    }

    /// Takes the file that the save of one large buffer wrote.
    ///
    /// Returns a warning for the report of the save.
    pub(super) fn adopt_large_save(
        &mut self,
        buffer: BufferId,
        saved: &LargeSaved,
        applied: SaveApplyOutcome,
    ) -> Option<&'static str> {
        if applied == SaveApplyOutcome::Stale {
            // The buffer changed behind the stream. It keeps its pieces of
            // the old file, which a rename left complete. A write in place
            // replaced these bytes, so no page of the buffer can be trusted.
            if !saved.in_place {
                self.large.forget_disk_file(buffer);
                return None;
            }
            self.large.set_read_only(buffer);
            return Some(LARGE_STALE_NOTE);
        }
        let paged = self.buffers.get(buffer)?.text().paged_text()?;
        self.large.adopt_saved(buffer, paged.file_number(), saved);
        self.large.keep_files(buffer, &paged.file_numbers());
        saved.in_place.then_some(LARGE_HISTORY_NOTE)
    }
}

#[cfg(test)]
#[path = "large_save_tests.rs"]
mod tests;
