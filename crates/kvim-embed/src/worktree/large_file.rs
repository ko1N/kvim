//! The text state of the active buffer, and the read of a part of its text.
//!
//! A file above `files.large_file_bytes` opens as a large file: the editor
//! reads pages of it and never holds the whole text. A host sees the storage
//! and the load state here, and reads a line range through a request. See
//! `docs/large-files.md`.

use kvim_tui::__private::{
    HostLoad, HostServices, HostStorage, HostTextOutcome, HostTextRange, HostTextRefusal,
    HostTextState,
};
use thiserror::Error;

use super::{SourceLineRange, WorktreeEditor};

/// How far the load of a large file is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferLoad {
    /// The load runs. The buffer holds the read part and grows at its end.
    Running {
        /// The bytes of the file that the load read.
        read_bytes: u64,
        /// The bytes of the file.
        total_bytes: u64,
    },
    /// The load ended in front of the end of the file. The loaded part stays
    /// as a read-only buffer.
    Stopped,
    /// The buffer holds the complete file.
    Complete,
}

/// The storage of one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferStorage {
    /// The buffer holds its whole text in memory.
    Whole,
    /// The buffer reads pages of a large file.
    Large {
        /// How far the load is.
        load: BufferLoad,
        /// Whether the buffer refuses each edit.
        read_only: bool,
    },
}

/// Whether the services that read the whole text run for one buffer.
///
/// These are the language server, the formatter, the commit marks, and the
/// merge of an outside change. They follow the present size of the buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WholeTextServices {
    /// The services run.
    Available,
    /// The buffer holds more bytes than the threshold, so they are off.
    AboveThreshold {
        /// The threshold of `files.large_file_bytes`.
        threshold_bytes: u64,
    },
    /// The load of the large file runs, so they are off.
    Loading,
}

/// The text state of the active buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BufferTextState {
    storage: BufferStorage,
    bytes: u64,
    lines: usize,
    services: WholeTextServices,
    save_percent: Option<u8>,
}

impl BufferTextState {
    /// Returns the storage, and the load state of a large file.
    #[must_use]
    pub const fn storage(self) -> BufferStorage {
        self.storage
    }

    /// Reports whether the buffer reads pages of a large file.
    #[must_use]
    pub const fn is_large(self) -> bool {
        matches!(self.storage, BufferStorage::Large { .. })
    }

    /// Returns the bytes of the file content that the buffer holds now.
    ///
    /// A running load counts the read part.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.bytes
    }

    /// Returns the lines that the buffer holds now.
    #[must_use]
    pub const fn lines(self) -> usize {
        self.lines
    }

    /// Reports whether the services that read the whole text run.
    #[must_use]
    pub const fn services(self) -> WholeTextServices {
        self.services
    }

    /// Returns the written part of a running save of a large file, in percent.
    ///
    /// A large file streams its save, so the write can take long. `None`
    /// means that no such save runs.
    #[must_use]
    pub const fn save_percent(self) -> Option<u8> {
        self.save_percent
    }
}

/// The part of the active buffer that a host reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferTextRange {
    /// The complete text. A buffer above the threshold refuses it.
    Whole,
    /// The lines of one range, with their line endings.
    Lines(SourceLineRange),
}

/// The identity of one text read of one editor.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BufferTextRequestId(u64);

impl BufferTextRequestId {
    /// Returns the number of the request.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why a text read started no read.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum BufferTextRefusal {
    /// The editor no longer accepts operations.
    #[error("the editor is closed")]
    NoEditor,
    /// The complete text is above the threshold. Read a line range instead.
    #[error("the buffer holds {bytes} bytes, above the large-file threshold of {threshold_bytes}")]
    Large {
        /// The bytes that the buffer holds.
        bytes: u64,
        /// The threshold of `files.large_file_bytes`.
        threshold_bytes: u64,
    },
    /// The complete text is not known, because the load of the file runs.
    #[error("the large file still loads")]
    Loading,
    /// The range names a line that the buffer does not hold.
    #[error("the buffer holds {line_count} complete lines")]
    Lines {
        /// The complete lines that the buffer holds now.
        line_count: usize,
    },
}

/// What one text read found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BufferTextOutcome {
    /// The text of the range at the time of the request.
    Text(String),
    /// The range holds more bytes than the threshold, so no text was read.
    TooLong {
        /// The bytes of the range.
        bytes: u64,
        /// The threshold of `files.large_file_bytes`.
        threshold_bytes: u64,
    },
    /// A page of the file did not read, the buffer closed, or the read was
    /// stopped.
    Unreadable,
}

/// The result of one text read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BufferText {
    request: BufferTextRequestId,
    outcome: BufferTextOutcome,
}

impl BufferText {
    /// Returns the identity that [`WorktreeEditor::request_buffer_text`]
    /// returned.
    #[must_use]
    pub const fn request(&self) -> BufferTextRequestId {
        self.request
    }

    /// Returns what the read found.
    #[must_use]
    pub const fn outcome(&self) -> &BufferTextOutcome {
        &self.outcome
    }

    /// Returns what the read found, with its text.
    #[must_use]
    pub fn into_outcome(self) -> BufferTextOutcome {
        self.outcome
    }
}

impl WorktreeEditor {
    /// Returns the storage, the load state, and the size of the active buffer.
    ///
    /// The call reads no file. A host draws its own load indicator from it,
    /// and learns whether the language services run.
    ///
    /// ```
    /// use kvim_embed::{BufferStorage, WholeTextServices, WorktreeEditor};
    /// use ratatui::layout::Rect;
    ///
    /// # let temp = tempfile::tempdir()?;
    /// # let root = temp.path();
    /// let editor = WorktreeEditor::builder(&root, Rect::new(0, 0, 40, 6)).open()?;
    /// let state = editor.buffer_text_state();
    /// assert_eq!(state.storage(), BufferStorage::Whole);
    /// assert_eq!(state.services(), WholeTextServices::Available);
    /// assert!(!state.is_large());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn buffer_text_state(&self) -> BufferTextState {
        let HostTextState {
            storage,
            bytes,
            lines,
            services,
            save_percent,
        } = self.inner().host_text_state();
        BufferTextState {
            storage: match storage {
                HostStorage::Whole => BufferStorage::Whole,
                HostStorage::Large { load, read_only } => BufferStorage::Large {
                    load: match load {
                        HostLoad::Running { read, total } => BufferLoad::Running {
                            read_bytes: read,
                            total_bytes: total,
                        },
                        HostLoad::Stopped => BufferLoad::Stopped,
                        HostLoad::Complete => BufferLoad::Complete,
                    },
                    read_only,
                },
            },
            bytes,
            lines,
            services: match services {
                HostServices::Available => WholeTextServices::Available,
                HostServices::Above { threshold } => WholeTextServices::AboveThreshold {
                    threshold_bytes: threshold,
                },
                HostServices::Loading => WholeTextServices::Loading,
            },
            save_percent,
        }
    }

    /// Starts the read of one part of the active buffer.
    ///
    /// The text is the one of this call, so a later edit does not change the
    /// result. A newer request makes this one obsolete. A large file reads its
    /// pages on a worker: call [`Self::dispatch`], apply the completions, and
    /// take the result with [`Self::take_buffer_text`].
    ///
    /// # Errors
    ///
    /// Returns [`BufferTextRefusal::Large`] or [`BufferTextRefusal::Loading`]
    /// for the complete text of a buffer above the threshold. Returns
    /// [`BufferTextRefusal::Lines`] for a line that the buffer does not hold.
    ///
    /// ```
    /// use kvim_embed::{BufferTextOutcome, BufferTextRange, WorktreeEditor};
    /// use ratatui::layout::Rect;
    ///
    /// # let temp = tempfile::tempdir()?;
    /// # let root = temp.path();
    /// let mut editor = WorktreeEditor::builder(&root, Rect::new(0, 0, 40, 6)).open()?;
    /// let request = editor.request_buffer_text(BufferTextRange::Whole)?;
    /// // A buffer that holds its whole text answers at once.
    /// let text = editor.take_buffer_text().expect("the buffer is in memory");
    /// assert_eq!(text.request(), request);
    /// assert_eq!(text.outcome(), &BufferTextOutcome::Text(String::new()));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn request_buffer_text(
        &mut self,
        range: BufferTextRange,
    ) -> Result<BufferTextRequestId, BufferTextRefusal> {
        let range = match range {
            BufferTextRange::Whole => HostTextRange::Whole,
            BufferTextRange::Lines(lines) => {
                let line =
                    |line: u32| usize::try_from(line).expect("the published line bound fits usize");
                HostTextRange::Lines(line(lines.first()) - 1..line(lines.last()))
            }
        };
        match self.inner_mut().request_host_text(range) {
            Ok(id) => Ok(BufferTextRequestId(id.0)),
            Err(HostTextRefusal::NoEditor) => Err(BufferTextRefusal::NoEditor),
            Err(HostTextRefusal::Large { bytes, threshold }) => Err(BufferTextRefusal::Large {
                bytes,
                threshold_bytes: threshold,
            }),
            Err(HostTextRefusal::Loading) => Err(BufferTextRefusal::Loading),
            Err(HostTextRefusal::Lines { line_count }) => {
                Err(BufferTextRefusal::Lines { line_count })
            }
        }
    }

    /// Takes the result of the newest text read.
    #[must_use]
    pub fn take_buffer_text(&mut self) -> Option<BufferText> {
        let result = self.inner_mut().take_host_text()?;
        Some(BufferText {
            request: BufferTextRequestId(result.id.0),
            outcome: match result.outcome {
                HostTextOutcome::Text(text) => BufferTextOutcome::Text(text),
                HostTextOutcome::TooLong { bytes, threshold } => BufferTextOutcome::TooLong {
                    bytes,
                    threshold_bytes: threshold,
                },
                HostTextOutcome::Unreadable => BufferTextOutcome::Unreadable,
            },
        })
    }
}

#[cfg(test)]
#[path = "large_file_tests.rs"]
mod tests;
