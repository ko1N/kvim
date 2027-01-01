//! The persistent undo file.
//!
//! kvim writes one undo file for each saved buffer, so undo history survives a
//! restart. The file holds the hash of the saved text and the chain of undo
//! steps below it, each with its removed and its inserted texts. It holds no
//! base text: loading walks the chain backward from the saved text and replays
//! it, so the restored history uses the same transactions as a live session.
//!
//! The format holds no redo history above the saved state, because kvim writes
//! the file at save time and the saved state is then the newest state.
//!
//! `docs/large-files.md` owns the rule (D-046) and `docs/files.md` owns the
//! location, the format, and the invalidation rule. Keep them in agreement.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use kvim_core::{
    NotResident, PageIndex, RecordedChange, RecordedStep, TextBuffer, TextRead,
    UNDO_HISTORY_ENTRIES_MAX,
};
use kvim_settings::LARGE_FILE_BYTES;

use super::file::FileTarget;
use super::hash::content_hash;
use crate::open::{create_private_directories, read_bounded, replace_private_file};

/// The first bytes of every undo file.
const UNDO_FILE_MAGIC: [u8; 8] = *b"KVIMUNDO";

/// The format version in the undo file header.
///
/// A file with another version is not readable, so kvim ignores it.
pub const UNDO_FILE_VERSION: u32 = 2;

/// The bytes of the header: magic, version, content length, content hash, and
/// step count.
const HEADER_BYTES: usize = 8 + 4 + 8 + 8 + 8;

/// The fixed bytes of one step: cursor, line flags, change count, checksum.
const STEP_BYTES: usize = 8 + 1 + 8 + 8;

/// The fixed bytes of one change: start and the lengths of both texts.
const CHANGE_BYTES: usize = 8 + 8 + 8;

/// The largest encoded size of the steps of one undo file.
///
/// Anchor: equal to `LARGE_FILE_BYTES`, the rule of one text in memory (D-046).
const STEPS_BYTES_MAX: usize = LARGE_FILE_BYTES as usize;

/// The largest undo file that kvim reads: the header and the bounded steps.
const UNDO_FILE_READ_BYTES: u64 = (HEADER_BYTES + STEPS_BYTES_MAX) as u64;

/// The line flag of the text before a step.
const LINES_BEFORE: u8 = 1;

/// The line flag of the text after a step.
const LINES_AFTER: u8 = 2;

/// The directory name that holds every undo file.
const UNDO_DIRECTORY: &str = "kvim/undo";

/// The file extension of one undo file.
const UNDO_FILE_EXTENSION: &str = "kvu";

/// The undo history of one buffer in a form that survives a restart.
///
/// The steps lead to the saved file content, oldest first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndoRecord {
    steps: Vec<RecordedStep>,
}

impl UndoRecord {
    /// Returns the record of no step. Its write removes the undo file.
    #[must_use]
    pub const fn empty() -> Self {
        Self { steps: Vec::new() }
    }

    /// Reads the undo chain below the current state of one buffer.
    ///
    /// The record keeps the newest steps whose encoded texts sum to the
    /// large-file threshold at most. An older step and a step above that sum
    /// stay in memory for the session only. The read copies no text of the
    /// buffer itself.
    #[must_use]
    pub fn capture(buffer: &TextBuffer) -> Self {
        let mut steps = Vec::new();
        let mut bytes = 0;
        for step in buffer.applied_steps().rev() {
            let size = STEP_BYTES + step.change_count() * CHANGE_BYTES + step.text_bytes();
            bytes += size;
            if bytes > STEPS_BYTES_MAX || step.change_count() == 0 {
                break;
            }
            steps.push(step.to_recorded());
        }
        debug_assert!(steps.len() <= UNDO_HISTORY_ENTRIES_MAX);
        steps.reverse();
        Self { steps }
    }

    /// Reads the undo chain below the current state of one large buffer.
    ///
    /// The record keeps the newest steps whose encoded texts fit the same sum
    /// as [`UndoRecord::capture`]. A larger step, and each step below it, stay
    /// in memory for the session only (D-046). The steps hold no text, so the
    /// call reads the pages of each kept change: only a worker calls it.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when a page does not read, or when the buffer
    /// is no large buffer.
    pub fn capture_large(buffer: &TextBuffer) -> TextRead<Self> {
        let paged = buffer.paged_text().ok_or(NotResident)?;
        let mut steps = paged.recorded_steps(STEPS_BYTES_MAX)?;
        // The framing of each step counts too, so the oldest steps leave first.
        let framed = |step: &RecordedStep| {
            STEP_BYTES
                + step
                    .changes
                    .iter()
                    .map(|change| CHANGE_BYTES + change.removed.len() + change.inserted.len())
                    .sum::<usize>()
        };
        let mut bytes: usize = steps.iter().map(framed).sum();
        let mut first = 0;
        while bytes > STEPS_BYTES_MAX {
            bytes -= framed(&steps[first]);
            first += 1;
        }
        steps.drain(..first);
        Ok(Self { steps })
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
        self.encode_for(content.len() as u64, content_hash(content.as_bytes()))
    }

    /// Writes the record with a given identity of the saved content: its
    /// length and its hash.
    ///
    /// A large file passes the hash that its streamed save computed, because
    /// no step holds its complete text.
    #[must_use]
    pub fn encode_for(&self, len_bytes: u64, saved_hash: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&UNDO_FILE_MAGIC);
        bytes.extend_from_slice(&UNDO_FILE_VERSION.to_le_bytes());
        bytes.extend_from_slice(&len_bytes.to_le_bytes());
        bytes.extend_from_slice(&saved_hash.to_le_bytes());
        bytes.extend_from_slice(&(self.steps.len() as u64).to_le_bytes());
        for step in &self.steps {
            let start = bytes.len();
            bytes.extend_from_slice(&(step.cursor_before as u64).to_le_bytes());
            let flags = if step.lines_before { LINES_BEFORE } else { 0 }
                | if step.lines_after { LINES_AFTER } else { 0 };
            bytes.push(flags);
            bytes.extend_from_slice(&(step.changes.len() as u64).to_le_bytes());
            for change in &step.changes {
                bytes.extend_from_slice(&(change.start as u64).to_le_bytes());
                write_text(&mut bytes, &change.removed);
                write_text(&mut bytes, &change.inserted);
            }
            let checksum = content_hash(&bytes[start..]);
            bytes.extend_from_slice(&checksum.to_le_bytes());
        }
        bytes
    }

    /// Reads one record that belongs to the given file content.
    ///
    /// Returns `None` for another magic value, another version, another
    /// content, a failed step checksum, a malformed body, or a body above the
    /// bounds. An ignored undo file is not a failure.
    #[must_use]
    pub fn decode(bytes: &[u8], content: &str) -> Option<Self> {
        Self::decode_for(
            bytes,
            content.len() as u64,
            content_hash(content.as_bytes()),
        )
    }

    /// Reads one record that belongs to the content of this length and hash.
    ///
    /// The rules of [`UndoRecord::decode`] apply.
    #[must_use]
    pub fn decode_for(bytes: &[u8], len_bytes: u64, saved_hash: u64) -> Option<Self> {
        if bytes.len() as u64 > UNDO_FILE_READ_BYTES {
            return None;
        }
        let mut reader = Reader::new(bytes);
        if reader.take(UNDO_FILE_MAGIC.len())? != UNDO_FILE_MAGIC {
            return None;
        }
        if reader.u32()? != UNDO_FILE_VERSION {
            return None;
        }
        // The recorded content identity decides whether this chain still
        // belongs to the file that the editor just loaded.
        if reader.u64()? != len_bytes || reader.u64()? != saved_hash {
            return None;
        }
        let count = usize::try_from(reader.u64()?).ok()?;
        if count > UNDO_HISTORY_ENTRIES_MAX {
            return None;
        }
        let mut steps = Vec::with_capacity(count);
        for _ in 0..count {
            steps.push(read_step(&mut reader)?);
        }
        if !reader.is_finished() {
            return None;
        }
        Some(Self { steps })
    }

    /// Builds one buffer that holds the file content and this undo history.
    ///
    /// Returns `None` when a step does not match the text that the backward
    /// walk reaches. That check protects the buffer against a stale or damaged
    /// record that passed the header check.
    #[must_use]
    pub fn restore(&self, content: &str) -> Option<TextBuffer> {
        TextBuffer::with_history(content, &self.steps)
    }

    /// Builds one large buffer that holds its saved text and this undo
    /// history, or `None` when a step does not match.
    ///
    /// The walk reads the pages of each change, so only a worker calls it, and
    /// the load of `text` must be complete.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when a page does not read, or when `text` is no
    /// large buffer.
    pub fn restore_large(&self, text: &TextBuffer) -> TextRead<Option<TextBuffer>> {
        let paged = text.paged_text().ok_or(NotResident)?;
        Ok(paged
            .with_recorded_history(&self.steps)?
            .map(TextBuffer::paged))
    }
}

/// Reads one step and checks its checksum.
fn read_step(reader: &mut Reader<'_>) -> Option<RecordedStep> {
    let start = reader.at;
    let cursor_before = usize::try_from(reader.u64()?).ok()?;
    let flags = reader.take(1)?[0];
    if flags & !(LINES_BEFORE | LINES_AFTER) != 0 {
        return None;
    }
    let count = usize::try_from(reader.u64()?).ok()?;
    // Each change takes its fixed bytes, so the rest of the body bounds the count.
    if count == 0 || count > reader.remaining() / CHANGE_BYTES {
        return None;
    }
    let mut changes = Vec::with_capacity(count);
    for _ in 0..count {
        let start = usize::try_from(reader.u64()?).ok()?;
        let removed = reader.text()?;
        let inserted = reader.text()?;
        changes.push(RecordedChange {
            start,
            removed,
            inserted,
        });
    }
    let checksum = content_hash(&reader.bytes[start..reader.at]);
    if reader.u64()? != checksum {
        return None;
    }
    Some(RecordedStep {
        cursor_before,
        lines_before: flags & LINES_BEFORE != 0,
        lines_after: flags & LINES_AFTER != 0,
        changes,
    })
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
    let bytes = read_bounded(undo_path, UNDO_FILE_READ_BYTES).ok()?;
    UndoRecord::decode(&bytes, content)
}

/// The reason that one undo file was not written.
///
/// The save that carried the write stays correct. The editor keeps the
/// in-memory undo history, and the next restart cannot restore it.
#[derive(Debug, thiserror::Error)]
pub enum UndoFileError {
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
/// Returns [`UndoFileError`] when the state directory or the file cannot be
/// written.
pub fn write_record(
    undo_path: &Path,
    record: &UndoRecord,
    content: &str,
) -> Result<(), UndoFileError> {
    let (len_bytes, hash) = (content.len() as u64, content_hash(content.as_bytes()));
    write_record_for(undo_path, record, len_bytes, hash)
}

/// Writes one record for the saved content of a given length and hash.
fn write_record_for(
    undo_path: &Path,
    record: &UndoRecord,
    len_bytes: u64,
    saved_hash: u64,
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
    let bytes = record.encode_for(len_bytes, saved_hash);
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

/// Returns the hash that names the content of one large file in its undo
/// file: the hash of the checksums of its pages.
///
/// The streamed save builds the page index of the new file, and the next open
/// builds or reads the same index. So neither side reads the file for it.
///
/// # Examples
///
/// ```
/// use kvim_core::{PageIndex, PageNumber, PageSummary};
/// use kvim_workspace::page_index_hash;
///
/// let index_of = |checksum| {
///     let mut index = PageIndex::new();
///     index
///         .extend(PageNumber::new(0), [PageSummary::scan(b"one\n", checksum)])
///         .expect("the page starts the index");
///     index
/// };
/// assert_eq!(page_index_hash(&index_of(1)), page_index_hash(&index_of(1)));
/// assert_ne!(page_index_hash(&index_of(1)), page_index_hash(&index_of(2)));
/// ```
#[must_use]
pub fn page_index_hash(index: &PageIndex) -> u64 {
    let mut checksums = Vec::with_capacity(index.page_count() as usize * 8);
    for page in index.iter() {
        checksums.extend_from_slice(&page.checksum.to_le_bytes());
    }
    content_hash(&checksums)
}

/// Writes the undo record of one saved large file.
///
/// `record` holds the steps below the saved text, which the worker captured
/// in front of the save, and `index` is the page index of the written file.
///
/// # Errors
///
/// Returns [`UndoFileError`] when the state directory or the file cannot be
/// written.
pub fn write_large_record(
    undo_path: &Path,
    record: &UndoRecord,
    index: &PageIndex,
) -> Result<(), UndoFileError> {
    write_record_for(
        undo_path,
        record,
        index.len_bytes().get(),
        page_index_hash(index),
    )
}

/// Returns one loaded large buffer with the undo history of its undo file.
///
/// Every failure returns `None`, as for a whole file. `text` reads its pages
/// on the worker that calls this, and its load must be complete.
#[must_use]
pub fn restore_large_record(undo_path: &Path, text: &TextBuffer) -> Option<TextBuffer> {
    let paged = text.paged_text().filter(|paged| !paged.is_loading())?;
    let bytes = read_bounded(undo_path, UNDO_FILE_READ_BYTES).ok()?;
    let index = paged.index();
    let record = UndoRecord::decode_for(&bytes, index.len_bytes().get(), page_index_hash(index))?;
    record.restore_large(text).ok().flatten()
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

    /// Returns the number of bytes after the read position.
    const fn remaining(&self) -> usize {
        self.bytes.len() - self.at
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
        // The take below fails for a length past the end of the body.
        let len = usize::try_from(self.u64()?).ok()?;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

#[cfg(test)]
#[path = "undo_file_tests.rs"]
mod tests;
