//! The text state that a host reads, and the read of a part of a buffer.
//!
//! A host sees whether the active buffer is large, how far its load is, and
//! whether the services that read the whole text run. It reads a line range
//! through a request with an identity. A large buffer answers from a worker,
//! because the event loop holds only the pinned pages. See
//! `docs/large-files.md` (The Facade).

use std::ops::Range;

use kvim_core::{CharRange, TextBuffer, TextRead};
use kvim_workspace::BufferId;
use tokio_util::sync::CancellationToken;

use crate::session::large_file::LargeAccess;

/// How far the load of a large buffer is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostLoad {
    /// The index pass runs. The values are bytes of the file.
    Running {
        /// The bytes that the pass read.
        read: u64,
        /// The bytes of the file.
        total: u64,
    },
    /// The pass ended in front of the end of the file. The loaded part stays.
    Stopped,
    /// The buffer holds the complete file.
    Complete,
}

/// The storage of one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostStorage {
    /// The buffer holds its whole text in memory.
    Whole,
    /// The buffer reads pages of its file.
    Large {
        /// How far the load is.
        load: HostLoad,
        /// Whether the buffer refuses each edit.
        read_only: bool,
    },
}

/// Whether the services that read the whole text run for one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostServices {
    /// The language server, the formatter, the commit marks, and the merge run.
    Available,
    /// The buffer holds more bytes than the threshold, so they are off.
    Above {
        /// The threshold of `files.large_file_bytes`.
        threshold: u64,
    },
    /// The load of the large file runs, so they are off.
    Loading,
}

/// The text state of the active buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostTextState {
    /// The storage of the buffer.
    pub storage: HostStorage,
    /// The bytes of the file content that the buffer holds now.
    pub bytes: u64,
    /// The lines that the buffer holds now.
    pub lines: usize,
    /// Whether the services that read the whole text run.
    pub services: HostServices,
    /// The written part of a running save of a large buffer, in percent.
    pub save_percent: Option<u8>,
}

/// The part of the active buffer that a host reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostTextRange {
    /// The complete text.
    Whole,
    /// The lines of a zero-based range, with their line endings.
    Lines(Range<usize>),
}

/// The identity of one text read.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HostTextId(pub u64);

/// Why a text read started no read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostTextRefusal {
    /// The editor no longer accepts operations.
    NoEditor,
    /// The complete text is above the threshold.
    Large {
        /// The bytes that the buffer holds.
        bytes: u64,
        /// The threshold of `files.large_file_bytes`.
        threshold: u64,
    },
    /// The complete text is not known, because the load runs.
    Loading,
    /// The range holds no line, or a line that the buffer does not hold.
    Lines {
        /// The complete lines that the buffer holds now.
        line_count: usize,
    },
}

/// What one text read found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostTextOutcome {
    /// The text of the range at the time of the request.
    Text(String),
    /// The range holds more bytes than the threshold.
    TooLong {
        /// The bytes of the range.
        bytes: u64,
        /// The threshold of `files.large_file_bytes`.
        threshold: u64,
    },
    /// A page of the file did not read, or the read was stopped.
    Unreadable,
}

/// The result of one text read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostTextResult {
    /// The identity that the request returned.
    pub id: HostTextId,
    /// What the read found.
    pub outcome: HostTextOutcome,
}

/// One read that a worker runs.
#[derive(Debug)]
pub(crate) struct HostTextJob {
    id: HostTextId,
    text: TextBuffer,
    access: LargeAccess,
    range: HostTextRange,
    threshold: u64,
}

impl HostTextJob {
    /// Reads the range from the files. The call blocks, so only a worker
    /// calls it. A cancel ends it at the next page.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> HostTextResult {
        let text = self.access.worker_text(&self.text, cancellation);
        HostTextResult {
            id: self.id,
            outcome: read(text, &self.range, self.threshold),
        }
    }
}

/// Reads one range of `text`. Every page of `text` must be readable here.
pub(crate) fn read(mut text: TextBuffer, range: &HostTextRange, threshold: u64) -> HostTextOutcome {
    text.pin_all();
    let found = || -> TextRead<HostTextOutcome> {
        let lines = match range {
            HostTextRange::Whole => return Ok(HostTextOutcome::Text(text.file_content()?)),
            HostTextRange::Lines(lines) => lines,
        };
        let position = |line: usize| -> TextRead<_> {
            match text.line_index(line) {
                Ok(line) => text.line_start(line),
                Err(_) => Ok(text
                    .char_position(text.len_chars())
                    .expect("the length is a position of the text")),
            }
        };
        let (start, end) = (position(lines.start)?, position(lines.end)?);
        let bytes = text.char_to_byte(end)?.get() - text.char_to_byte(start)?.get();
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        if bytes > threshold {
            return Ok(HostTextOutcome::TooLong { bytes, threshold });
        }
        let range = CharRange::new(start, end).expect("the lines of a range are in order");
        Ok(HostTextOutcome::Text(text.range_text(range)?))
    };
    found().unwrap_or(HostTextOutcome::Unreadable)
}

/// The read that waits for a worker.
#[derive(Debug)]
struct Waiting {
    id: HostTextId,
    buffer: BufferId,
    text: TextBuffer,
    range: HostTextRange,
}

/// The text reads of a host.
///
/// Anchor: structure. One read waits or runs, and one result waits for the
/// host. A newer request replaces both.
#[derive(Debug, Default)]
pub(crate) struct HostTexts {
    last: u64,
    waiting: Option<Waiting>,
    running: Option<HostTextId>,
    result: Option<HostTextResult>,
}

impl HostTexts {
    /// Returns the identity of a new read. It makes each older read obsolete.
    pub(crate) fn begin(&mut self) -> HostTextId {
        self.last += 1;
        self.waiting = None;
        self.result = None;
        HostTextId(self.last)
    }

    /// Keeps one read for a worker.
    pub(crate) fn wait(
        &mut self,
        id: HostTextId,
        buffer: BufferId,
        text: TextBuffer,
        range: HostTextRange,
    ) {
        self.waiting = Some(Waiting {
            id,
            buffer,
            text,
            range,
        });
    }

    /// Reports whether a worker reads.
    pub(crate) const fn runs(&self) -> bool {
        self.running.is_some()
    }

    /// Returns the buffer of the read that waits.
    pub(crate) fn waiting_buffer(&self) -> Option<BufferId> {
        self.waiting.as_ref().map(|waiting| waiting.buffer)
    }

    /// Takes the job of the waiting read. Without `access` the buffer closed,
    /// so the read ends as unreadable.
    pub(crate) fn take_job(
        &mut self,
        access: Option<LargeAccess>,
        threshold: u64,
    ) -> Option<HostTextJob> {
        let waiting = self.waiting.take()?;
        let Some(access) = access else {
            self.finish(HostTextResult {
                id: waiting.id,
                outcome: HostTextOutcome::Unreadable,
            });
            return None;
        };
        self.running = Some(waiting.id);
        Some(HostTextJob {
            id: waiting.id,
            text: waiting.text,
            access,
            range: waiting.range,
            threshold,
        })
    }

    /// Keeps the result of the newest read. Reports whether it was kept.
    pub(crate) fn finish(&mut self, result: HostTextResult) -> bool {
        if self.running == Some(result.id) {
            self.running = None;
        }
        if result.id.0 != self.last {
            return false;
        }
        self.result = Some(result);
        true
    }

    /// Ends the read whose worker gave no result.
    pub(crate) fn abandon(&mut self) {
        if let Some(id) = self.running.take() {
            let _kept = self.finish(HostTextResult {
                id,
                outcome: HostTextOutcome::Unreadable,
            });
        }
    }

    /// Takes the result that waits for the host.
    pub(crate) fn take_result(&mut self) -> Option<HostTextResult> {
        self.result.take()
    }
}
