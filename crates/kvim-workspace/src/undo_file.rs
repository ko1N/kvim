//! The persistent undo file.
//!
//! kvim writes one undo file for each saved buffer, so undo history survives a
//! restart. The file records the text states below the saved state as a base
//! text and a chain of forward changes. Loading replays that chain, so the
//! restored history uses the same transactions as a live editing session.
//!
//! The format holds no redo history above the saved state, because kvim writes
//! the file at save time and the saved state is then the newest state.
//!
//! `docs/files.md` owns the location, the version field, and the invalidation
//! rule. Keep both in agreement.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use kvim_core::{CharRange, EditTransaction, LineEnding, TextBuffer, TextChange};

use super::file::FileTarget;
use super::hash::content_hash;
use crate::open::{create_private_directories, read_bounded, replace_private_file};

/// The first bytes of every undo file.
const UNDO_FILE_MAGIC: [u8; 8] = *b"KVIMUNDO";

/// The format version in the undo file header.
///
/// A file with another version is not readable, so kvim ignores it.
pub const UNDO_FILE_VERSION: u32 = 1;

/// The largest number of undo steps that one undo file keeps.
///
/// Each step costs one complete text comparison when kvim writes the file, so
/// the bound also bounds the save cost. The remaining steps stay in memory for
/// the running session.
///
/// Anchor: temporary until an undo file that stores edits (D-022).
pub const UNDO_FILE_STEPS_MAX: usize = 64;

/// The largest amount of replacement text that one undo file keeps.
///
/// Anchor: temporary until an undo file that stores edits (D-022).
pub const UNDO_FILE_CHANGE_BYTES_MAX: usize = 1024 * 1024;

/// The largest undo file that kvim reads or writes, in bytes.
///
/// The value holds one base text of the maximum file size and the bounded
/// change chain above it.
///
/// Anchor: temporary until an undo file that stores edits (D-022).
pub const UNDO_FILE_BYTES_MAX: u64 = 8 * 1024 * 1024;

/// The directory name that holds every undo file.
const UNDO_DIRECTORY: &str = "kvim/undo";

/// The file extension of one undo file.
const UNDO_FILE_EXTENSION: &str = "kvu";

/// One recorded transaction of the undo chain.
///
/// The change replaces `removed_chars` characters at `start` with `inserted`.
/// The positions count characters, so a replay can never split a character.
#[derive(Clone, Debug, Eq, PartialEq)]
struct UndoStep {
    cursor_before: usize,
    start: usize,
    removed_chars: usize,
    inserted: String,
}

/// The undo history of one buffer in a form that survives a restart.
///
/// The base text is the oldest state that the record keeps. The steps lead from
/// that base text to the saved file content, in application order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndoRecord {
    base: String,
    steps: Vec<UndoStep>,
}

impl UndoRecord {
    /// Reads the undo chain below the current state of one buffer.
    ///
    /// The walk uses a copy of the buffer, so the live buffer keeps its history
    /// position. The walk stops at [`UNDO_FILE_STEPS_MAX`] steps or at
    /// [`UNDO_FILE_CHANGE_BYTES_MAX`] of replacement text.
    #[must_use]
    pub fn capture(buffer: &TextBuffer) -> Self {
        let mut history = buffer.clone();
        // The walk reads each complete state, so the copy holds every line.
        history.pin_all();
        let content = |history: &TextBuffer| {
            history
                .file_content()
                .expect("every line of the copy is resident")
        };
        let mut newer = history.to_string();
        // The base keeps an empty text for a state without a line, so a
        // restored undo to it writes no byte again.
        let mut base = content(&history);
        let mut steps = Vec::new();
        let mut bytes = 0;
        while steps.len() < UNDO_FILE_STEPS_MAX {
            let Some(cursor) = history.undo() else {
                break;
            };
            let older = history.to_string();
            let (start, removed_chars, inserted) = derive_change(&older, &newer);
            bytes += inserted.len();
            if bytes > UNDO_FILE_CHANGE_BYTES_MAX {
                break;
            }
            steps.push(UndoStep {
                cursor_before: cursor.get(),
                start,
                removed_chars,
                inserted,
            });
            newer = older;
            base = content(&history);
        }
        steps.reverse();
        Self { base, steps }
    }

    /// Reports whether the record holds no undo step.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Returns the number of undo steps.
    #[must_use]
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// Writes the record and the identity of the saved content.
    ///
    /// The header identity is the invalidation rule: a later load rejects the
    /// record when the file content no longer matches.
    #[must_use]
    pub fn encode(&self, content: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&UNDO_FILE_MAGIC);
        bytes.extend_from_slice(&UNDO_FILE_VERSION.to_le_bytes());
        bytes.extend_from_slice(&(content.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&content_hash(content.as_bytes()).to_le_bytes());
        write_text(&mut bytes, &self.base);
        bytes.extend_from_slice(&(self.steps.len() as u64).to_le_bytes());
        for step in &self.steps {
            bytes.extend_from_slice(&(step.cursor_before as u64).to_le_bytes());
            bytes.extend_from_slice(&(step.start as u64).to_le_bytes());
            bytes.extend_from_slice(&(step.removed_chars as u64).to_le_bytes());
            write_text(&mut bytes, &step.inserted);
        }
        bytes
    }

    /// Reads one record that belongs to the given file content.
    ///
    /// Returns `None` for another magic value, another version, another
    /// content, a malformed body, or a body above the bounds. An ignored undo
    /// file is not a failure.
    #[must_use]
    pub fn decode(bytes: &[u8], content: &str) -> Option<Self> {
        let mut reader = Reader::new(bytes);
        if reader.take(UNDO_FILE_MAGIC.len())? != UNDO_FILE_MAGIC {
            return None;
        }
        if reader.u32()? != UNDO_FILE_VERSION {
            return None;
        }
        // The recorded content identity decides whether this chain still
        // belongs to the file that the editor just loaded.
        if reader.u64()? != content.len() as u64
            || reader.u64()? != content_hash(content.as_bytes())
        {
            return None;
        }
        let base = reader.text()?;
        let count = usize::try_from(reader.u64()?).ok()?;
        if count > UNDO_FILE_STEPS_MAX {
            return None;
        }
        let mut steps = Vec::with_capacity(count);
        let mut change_bytes = 0;
        for _ in 0..count {
            let cursor_before = usize::try_from(reader.u64()?).ok()?;
            let start = usize::try_from(reader.u64()?).ok()?;
            let removed_chars = usize::try_from(reader.u64()?).ok()?;
            let inserted = reader.text()?;
            change_bytes += inserted.len();
            if change_bytes > UNDO_FILE_CHANGE_BYTES_MAX {
                return None;
            }
            steps.push(UndoStep {
                cursor_before,
                start,
                removed_chars,
                inserted,
            });
        }
        if !reader.is_finished() {
            return None;
        }
        Some(Self { base, steps })
    }

    /// Builds one buffer that holds the file content and this undo history.
    ///
    /// Returns `None` when the replay does not reproduce the file content
    /// exactly. That check protects the buffer against a stale or damaged
    /// record that passed the header check.
    #[must_use]
    pub fn restore(&self, content: &str, content_buffer: &TextBuffer) -> Option<TextBuffer> {
        // The buffer detects its line ending from the base text, so a base text
        // with another line ending would save the file with the wrong
        // terminator.
        if LineEnding::detect(&self.base) != LineEnding::detect(content) {
            return None;
        }
        let mut buffer = TextBuffer::from_text(&self.base, content_buffer.bytes_max()).ok()?;
        for step in &self.steps {
            let cursor = buffer.char_position(step.cursor_before).ok()?;
            let start = buffer.char_position(step.start).ok()?;
            let end = buffer
                .char_position(step.start.checked_add(step.removed_chars)?)
                .ok()?;
            let range = CharRange::new(start, end).ok()?;
            let change = TextChange::replace(range, step.inserted.clone());
            buffer.apply(EditTransaction::single(cursor, change)).ok()?;
        }
        let file = TextBuffer::from_text(content, content_buffer.bytes_max()).ok()?;
        if buffer.to_string() != file.to_string() {
            return None;
        }
        buffer.adopt_load_state(&file);
        buffer.mark_saved();
        Some(buffer)
    }
}

/// Returns the undo file of one target path under an injected state directory.
///
/// The name is the hash of the target path, so a long path stays inside the
/// file name limit of the filesystem. A hash collision cannot corrupt a buffer,
/// because the content check rejects a record of another file.
#[must_use]
pub fn undo_file_path(state: &Path, target: &FileTarget) -> PathBuf {
    let name = format!(
        "{:016x}.{UNDO_FILE_EXTENSION}",
        content_hash(target.as_path().as_os_str().as_encoded_bytes())
    );
    state.join(UNDO_DIRECTORY).join(name)
}

/// Reads the undo record of one file.
///
/// Every failure returns `None`, because an unreadable, unsupported, or
/// invalidated undo file must never fail the open.
#[must_use]
pub fn read_record(undo_path: &Path, content: &str) -> Option<UndoRecord> {
    let bytes = read_bounded(undo_path, UNDO_FILE_BYTES_MAX).ok()?;
    UndoRecord::decode(&bytes, content)
}

/// The reason that one undo file was not written.
///
/// The save that carried the write stays correct. The editor keeps the
/// in-memory undo history, and the next restart cannot restore it.
#[derive(Debug, thiserror::Error)]
pub enum UndoFileError {
    /// The encoded record is above [`UNDO_FILE_BYTES_MAX`].
    #[error("cannot write the undo file: the record has {bytes} bytes, above {limit} ({path})")]
    TooLarge {
        /// The undo file that the write targeted.
        path: PathBuf,
        /// The size of the encoded record.
        bytes: u64,
        /// The limit that the record passed.
        limit: u64,
    },
    /// The undo file path has no parent directory.
    #[error("cannot write the undo file: the path has no directory ({path})")]
    NoDirectory {
        /// The undo file that the write targeted.
        path: PathBuf,
    },
    /// The state directory of the undo file could not be created.
    #[error("cannot write the undo file: {source} ({path})")]
    Directory {
        /// The undo file that the write targeted.
        path: PathBuf,
        /// The operating-system cause.
        #[source]
        source: io::Error,
    },
    /// The undo file could not be written, replaced, or removed.
    #[error("cannot write the undo file: {source} ({path})")]
    Write {
        /// The undo file that the write targeted.
        path: PathBuf,
        /// The operating-system cause.
        #[source]
        source: io::Error,
    },
}

/// Writes the undo record of one file.
///
/// The write is best effort for the save, and the failure keeps its cause for
/// the caller to report. A record without a step removes a stale file instead
/// of writing an empty history.
///
/// # Errors
///
/// Returns [`UndoFileError`] when the record is too large, or when the state
/// directory or the file cannot be written.
pub fn write_record(
    undo_path: &Path,
    record: &UndoRecord,
    content: &str,
) -> Result<(), UndoFileError> {
    let write_failed = |source| UndoFileError::Write {
        path: undo_path.to_path_buf(),
        source,
    };
    if record.is_empty() {
        return match fs::remove_file(undo_path) {
            Err(source) if source.kind() != ErrorKind::NotFound => Err(write_failed(source)),
            _ => Ok(()),
        };
    }
    let bytes = record.encode(content);
    if bytes.len() as u64 > UNDO_FILE_BYTES_MAX {
        return Err(UndoFileError::TooLarge {
            path: undo_path.to_path_buf(),
            bytes: bytes.len() as u64,
            limit: UNDO_FILE_BYTES_MAX,
        });
    }
    let Some(directory) = undo_path.parent() else {
        return Err(UndoFileError::NoDirectory {
            path: undo_path.to_path_buf(),
        });
    };
    create_private_directories(directory).map_err(|source| UndoFileError::Directory {
        path: undo_path.to_path_buf(),
        source,
    })?;
    replace_private_file(undo_path, &bytes).map_err(write_failed)
}

/// Returns the change that leads from the older text to the newer text.
///
/// The change replaces the characters between the common prefix and the common
/// suffix, so one recorded transaction stays small.
fn derive_change(older: &str, newer: &str) -> (usize, usize, String) {
    let prefix = common_prefix_bytes(older, newer);
    let suffix = common_suffix_bytes(&older[prefix..], &newer[prefix..]);
    let removed = &older[prefix..older.len() - suffix];
    let inserted = &newer[prefix..newer.len() - suffix];
    (
        older[..prefix].chars().count(),
        removed.chars().count(),
        inserted.to_owned(),
    )
}

/// Returns the length of the shared start of two texts, in bytes.
fn common_prefix_bytes(left: &str, right: &str) -> usize {
    let mut shared = 0;
    for ((index, value), other) in left.char_indices().zip(right.chars()) {
        if value != other {
            return index;
        }
        shared = index + value.len_utf8();
    }
    shared
}

/// Returns the length of the shared end of two texts, in bytes.
fn common_suffix_bytes(left: &str, right: &str) -> usize {
    let mut shared = 0;
    let mut left_chars = left.chars().rev();
    let mut right_chars = right.chars().rev();
    loop {
        match (left_chars.next(), right_chars.next()) {
            (Some(value), Some(other)) if value == other => shared += value.len_utf8(),
            _ => return shared,
        }
    }
}

/// Writes one length-prefixed text.
fn write_text(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend_from_slice(&(text.len() as u64).to_le_bytes());
    bytes.extend_from_slice(text.as_bytes());
}

/// A bounded reader over one undo file body.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// Reports whether the reader consumed every byte.
    const fn is_finished(&self) -> bool {
        self.at == self.bytes.len()
    }

    /// Takes the next `count` bytes, or `None` past the end.
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    /// Takes one length-prefixed UTF-8 text.
    fn text(&mut self) -> Option<String> {
        let len = usize::try_from(self.u64()?).ok()?;
        if len as u64 > UNDO_FILE_BYTES_MAX {
            return None;
        }
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}
