//! The present-size rule of the services that read the whole text.
//!
//! A language server, the formatter, the commit marks, and the merge of an
//! outside change follow the present size of a buffer (D-046). This unit keeps
//! the buffers above the threshold, so a crossing shows one message and moves
//! the server document once. See `docs/large-files.md`.

use std::collections::BTreeSet;

use kvim_core::TextBuffer;
use kvim_workspace::BufferId;

use crate::session::large_file::LargeFiles;

/// The message of a buffer that grew above the threshold.
pub(crate) fn above_note(bytes: usize, threshold: u64) -> String {
    format!(
        "the buffer holds {bytes} bytes, above the large-file threshold of {threshold}: \
         no language server, no formatter, no commit marks, and no merge of outside changes"
    )
}

/// The message of a buffer that shrank to the threshold or below it.
pub(crate) const BELOW_NOTE: &str =
    "the buffer is within the large-file threshold again: its language services start";

/// One change of the side of the threshold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Crossing {
    /// The buffer grew above the threshold.
    Above,
    /// The buffer shrank to the threshold or below it.
    Below,
}

/// The buffers above the threshold.
///
/// Anchor: structure. The buffer list bounds the set, and the close of a
/// buffer removes its entry.
#[derive(Debug, Default)]
pub(crate) struct WholeText {
    above: BTreeSet<BufferId>,
}

impl WholeText {
    /// Records the present side of one buffer, and returns its crossing.
    pub(crate) fn record(&mut self, buffer: BufferId, above: bool) -> Option<Crossing> {
        if above {
            self.above.insert(buffer).then_some(Crossing::Above)
        } else {
            self.above.remove(&buffer).then_some(Crossing::Below)
        }
    }

    /// Forgets one buffer that closed.
    pub(crate) fn forget(&mut self, buffer: BufferId) {
        self.above.remove(&buffer);
    }
}

/// Returns a snapshot of one buffer whose whole text a worker can read.
///
/// A rope snapshot is one pointer. A large buffer gets a page source that
/// reads its file on the worker, because the loop source holds only the
/// pinned pages.
pub(crate) fn worker_text(large: &LargeFiles, buffer: BufferId, text: &TextBuffer) -> TextBuffer {
    match large.access(buffer) {
        Some(access) if text.is_large() => access.worker_copy(text),
        _ => text.snapshot(),
    }
}

#[cfg(test)]
#[path = "whole_text_tests.rs"]
mod tests;
