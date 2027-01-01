//! The appended change log of a recovery record, and its replay.
//!
//! Each checkpoint after the first appends one entry: the revision, the byte
//! offset of the change, the replaced text, and the inserted text, followed by
//! the hash of the entry. The replaced text is the context that checks the
//! replay. A large file also merges with it after an outside change. The replay
//! stops at the first damaged entry, so a torn tail keeps every change in
//! front of it. `docs/files.md` owns the format.

use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::path::Path;

use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};

use super::Reader;
use crate::durable::{FailurePoint, fail_at};
use crate::hash::content_hash;
use crate::open::open_regular_ambient;

/// The bytes of one part of the replay text.
///
/// Anchor: the page of a large file, 64 KiB (`docs/large-files.md`). An edit
/// copies at most two parts and its own text, so the replay of one change
/// costs no copy of the whole text. It is a buffer size, not a limit.
const PART_BYTES: usize = 64 * 1024;

/// One change of the recovered text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct LoggedChange {
    /// The revision of the buffer after this change.
    pub(super) revision: BufferRevision,
    /// The byte offset of the change in the text before it.
    pub(super) start: usize,
    /// The text that the change replaced.
    pub(super) removed: String,
    /// The text that the change inserted.
    pub(super) inserted: String,
}

impl LoggedChange {
    /// Returns the change that turns `old` into `new`, or `None` for equal
    /// texts. The change spans the bytes between the common prefix and the
    /// common suffix, at character boundaries.
    pub(super) fn between(old: &str, new: &str, revision: BufferRevision) -> Option<Self> {
        if old == new {
            return None;
        }
        let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());
        let mut prefix = old_bytes
            .iter()
            .zip(new_bytes)
            .position(|(left, right)| left != right)
            .unwrap_or(old_bytes.len().min(new_bytes.len()));
        while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let room = old_bytes.len().min(new_bytes.len()) - prefix;
        let mut suffix = old_bytes
            .iter()
            .rev()
            .zip(new_bytes.iter().rev())
            .take(room)
            .position(|(left, right)| left != right)
            .unwrap_or(room);
        while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)
        {
            suffix -= 1;
        }
        Some(Self {
            revision,
            start: prefix,
            removed: old[prefix..old.len() - suffix].to_owned(),
            inserted: new[prefix..new.len() - suffix].to_owned(),
        })
    }

    /// Encodes this change as one log entry: its length, its body, and the
    /// hash of the body.
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(48 + self.removed.len() + self.inserted.len());
        body.extend_from_slice(&self.revision.generation().get().to_le_bytes());
        body.extend_from_slice(&self.revision.version().get().to_le_bytes());
        body.extend_from_slice(&(self.start as u64).to_le_bytes());
        super::write_bytes(&mut body, self.removed.as_bytes());
        super::write_bytes(&mut body, self.inserted.as_bytes());
        let mut entry = Vec::with_capacity(body.len() + 16);
        super::write_bytes(&mut entry, &body);
        entry.extend_from_slice(&content_hash(&body).to_le_bytes());
        entry
    }

    /// Decodes the next entry, or `None` for a torn or damaged entry.
    pub(super) fn decode(reader: &mut Reader<'_>) -> Option<Self> {
        let body = reader.bytes()?;
        if reader.u64()? != content_hash(body) {
            return None;
        }
        let mut body = Reader::new(body);
        let generation = BufferGeneration::from_number(body.u64()?);
        let version = BufferVersion::from_number(body.u64()?);
        let start = usize::try_from(body.u64()?).ok()?;
        let removed = String::from_utf8(body.bytes()?.to_vec()).ok()?;
        let inserted = String::from_utf8(body.bytes()?.to_vec()).ok()?;
        body.is_finished().then_some(Self {
            revision: BufferRevision::new(generation, version),
            start,
            removed,
            inserted,
        })
    }
}

/// The text of a record after its valid entries.
pub(super) struct Replayed {
    pub(super) text: String,
    pub(super) revision: BufferRevision,
    /// The bytes of the record up to the end of the last valid entry.
    pub(super) valid_bytes: usize,
}

/// Replays the entries that follow the start text at `reader`.
///
/// An entry that is torn, fails its hash, or does not match the text ends the
/// replay. The entries in front of it stay.
pub(super) fn replay(start: &str, revision: BufferRevision, reader: &mut Reader<'_>) -> Replayed {
    let mut text = PartedText::new(start);
    let mut revision = revision;
    let mut valid_bytes = reader.at;
    while !reader.is_finished() {
        let Some(change) = LoggedChange::decode(reader) else {
            break;
        };
        if !text.replace(change.start, &change.removed, &change.inserted) {
            break;
        }
        revision = change.revision;
        valid_bytes = reader.at;
    }
    Replayed {
        text: text.into_string(),
        revision,
        valid_bytes,
    }
}

/// Appends one entry behind the first `valid_bytes` of a record and
/// synchronizes it. A torn entry of an earlier failed append goes first.
pub(super) fn append(path: &Path, valid_bytes: u64, entry: &[u8]) -> io::Result<()> {
    let (mut file, _) =
        open_regular_ambient(path, File::options().write(true)).map_err(io::Error::from)?;
    fail_at(FailurePoint::RecoveryWrite)?;
    file.set_len(valid_bytes)?;
    file.seek(SeekFrom::Start(valid_bytes))?;
    file.write_all(entry)?;
    file.sync_data()
}

/// A text in parts of about [`PART_BYTES`], so one replayed change copies
/// only the parts that it touches.
struct PartedText {
    parts: Vec<String>,
}

impl PartedText {
    fn new(text: &str) -> Self {
        let mut parts = Vec::new();
        split_into(text, &mut parts);
        Self { parts }
    }

    /// Replaces `removed` at byte `start` with `inserted`. Returns `false`,
    /// and changes nothing, when the text there is not `removed`.
    fn replace(&mut self, start: usize, removed: &str, inserted: &str) -> bool {
        let Some(end) = start.checked_add(removed.len()) else {
            return false;
        };
        let mut first = None;
        let mut last = None;
        let mut at = 0;
        let mut first_at = 0;
        for (index, part) in self.parts.iter().enumerate() {
            let next = at + part.len();
            if first.is_none() && start <= next {
                first = Some(index);
                first_at = at;
            }
            if end <= next {
                last = Some(index);
                break;
            }
            at = next;
        }
        if self.parts.is_empty() && end == 0 {
            split_into(inserted, &mut self.parts);
            return true;
        }
        let (Some(first), Some(last)) = (first, last) else {
            return false;
        };
        let mut joined: String = self.parts[first..=last].concat();
        let (local_start, local_end) = (start - first_at, end - first_at);
        if !joined.is_char_boundary(local_start)
            || !joined.is_char_boundary(local_end)
            || joined[local_start..local_end] != *removed
        {
            return false;
        }
        joined.replace_range(local_start..local_end, inserted);
        let mut replacement = Vec::new();
        split_into(&joined, &mut replacement);
        self.parts.splice(first..=last, replacement);
        true
    }

    fn into_string(self) -> String {
        self.parts.concat()
    }
}

/// Splits `text` into parts of about [`PART_BYTES`] at character boundaries.
fn split_into(text: &str, parts: &mut Vec<String>) {
    let mut rest = text;
    while rest.len() > 2 * PART_BYTES {
        let mut cut = PART_BYTES;
        while !rest.is_char_boundary(cut) {
            cut += 1;
        }
        parts.push(rest[..cut].to_owned());
        rest = &rest[cut..];
    }
    if !rest.is_empty() {
        parts.push(rest.to_owned());
    }
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
