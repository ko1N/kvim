//! Crash-recovery records for dirty file-backed buffers.
//!
//! A record holds the text of its first checkpoint and an appended log of the
//! later changes. A record of a large file holds no text: its log starts at the
//! file, and each change carries its replaced text (D-046). Recovery records are independent from atomic-save temporary
//! files and persistent undo records. `docs/files.md` owns their persistence
//! contract.

use cap_std::fs as cap_fs;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str;

use kvim_core::{
    BufferGeneration, BufferRevision, BufferVersion, PageIndex, PageNumber, TextBuffer, TextRead,
};
use thiserror::Error;

use super::durable::{
    DurableOutcome, FailurePoint, Indeterminate, RecoveryAction, RecoveryFailure, directory_synced,
    fail_at,
};
use super::file::{FileIdentity, FileTarget, StagingMode, create_staging};
use super::hash::content_hash;
use crate::open::{create_private_directories, open_directory, read_bounded};

mod large;
mod log;
mod slot;

pub use large::{LargeReplay, RecoveredChange, replay_large_changes};
pub use slot::{
    Protection, RECOVERY_NAMES_MAX, RecoveryHandle, RecoveryRefusal, RecoveryScan, UndecidedRecord,
};

/// The format version that kvim writes in every recovery record header.
///
/// Version 3 appends the log of changes. The reader still lists a version 2
/// record, which holds one complete text, and never removes it on its own.
pub const RECOVERY_RECORD_VERSION: u32 = 3;

/// The version of a record that holds one complete text and no log.
const RECOVERY_RECORD_VERSION_TEXT: u32 = 2;

const RECOVERY_RECORD_MAGIC: [u8; 8] = *b"KVIMRECV";
const RECOVERY_DIRECTORY: &str = "kvim/recovery";
const RECOVERY_RECORD_EXTENSION: &str = "kvr";
/// The fixed bytes of one record: the magic, the version, and eight 64-bit
/// fields (the path length, the baseline tag, length, and hash, the generation,
/// the version, the text length, and the text hash).
///
/// Anchor: arithmetic over the fields of the record layout, not a limit (D-018).
const RECOVERY_HEADER_BYTES: usize = 8 + 4 + 8 * 8;

/// The disk state that a recovery record expects before restoration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryBaseline {
    /// The target did not exist when the recovered buffer began.
    Missing,
    /// The target held this exact saved content.
    Saved {
        /// The saved file length in bytes.
        len_bytes: u64,
        /// The saved file content hash.
        content_hash: u64,
    },
    /// The target held a large file. Its identity and the checksum of its
    /// first page name it, because the open reads no other page (D-046).
    Large {
        /// The file size in bytes.
        len_bytes: u64,
        /// The device that held the file.
        device: u64,
        /// The number of the file on that device.
        inode: u64,
        /// The checksum of the first page of the file.
        first_page: u64,
    },
}

impl RecoveryBaseline {
    /// Captures the baseline of saved text.
    #[must_use]
    pub fn saved(content: &str) -> Self {
        Self::Saved {
            len_bytes: content.len() as u64,
            content_hash: content_hash(content.as_bytes()),
        }
    }

    /// Captures the baseline of a large file from its identity and the page
    /// index that its open read.
    #[must_use]
    pub fn large(identity: &FileIdentity, index: &PageIndex) -> Self {
        Self::Large {
            len_bytes: identity.len_bytes,
            device: identity.node.device,
            inode: identity.node.inode,
            first_page: index
                .totals(PageNumber::new(0))
                .map_or(0, |totals| totals.checksum),
        }
    }

    /// Reports whether the baseline names a large file, whose record holds
    /// changes and no text.
    #[must_use]
    pub const fn is_large(&self) -> bool {
        matches!(self, Self::Large { .. })
    }

    /// Returns whether this baseline describes the current disk content.
    #[must_use]
    pub fn matches_disk(&self, content: Option<&str>) -> bool {
        match (self, content) {
            (Self::Missing, None) => true,
            (Self::Saved { .. } | Self::Large { .. }, None)
            | (Self::Missing | Self::Large { .. }, Some(_)) => false,
            (
                Self::Saved {
                    len_bytes,
                    content_hash: recorded_hash,
                },
                Some(content),
            ) => {
                *len_bytes == content.len() as u64
                    && *recorded_hash == content_hash(content.as_bytes())
            }
        }
    }

    fn encode(&self, bytes: &mut Vec<u8>) {
        match self {
            Self::Missing => bytes.extend_from_slice(&0_u64.to_le_bytes()),
            Self::Saved {
                len_bytes,
                content_hash,
            } => {
                bytes.extend_from_slice(&1_u64.to_le_bytes());
                bytes.extend_from_slice(&len_bytes.to_le_bytes());
                bytes.extend_from_slice(&content_hash.to_le_bytes());
            }
            Self::Large {
                len_bytes,
                device,
                inode,
                first_page,
            } => {
                for value in [2, *len_bytes, *device, *inode, *first_page] {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
    }

    fn decode(reader: &mut Reader<'_>) -> Option<Self> {
        match reader.u64()? {
            0 => Some(Self::Missing),
            1 => Some(Self::Saved {
                len_bytes: reader.u64()?,
                content_hash: reader.u64()?,
            }),
            2 => Some(Self::Large {
                len_bytes: reader.u64()?,
                device: reader.u64()?,
                inode: reader.u64()?,
                first_page: reader.u64()?,
            }),
            _ => None,
        }
    }
}

/// One complete dirty-buffer checkpoint that survives an interrupted process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryRecord {
    target: PathBuf,
    baseline: RecoveryBaseline,
    revision: BufferRevision,
    text: String,
    /// The changes of a large file, oldest first. A whole file holds none.
    changes: Vec<RecoveredChange>,
}

impl RecoveryRecord {
    /// Creates a record for one absolute target, with an empty log.
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryError::TargetNotUtf8`] when the target path is not
    /// UTF-8 text.
    pub fn new(
        target: &FileTarget,
        baseline: RecoveryBaseline,
        revision: BufferRevision,
        text: String,
    ) -> Result<Self, RecoveryError> {
        if target.as_path().to_str().is_none() {
            return Err(RecoveryError::TargetNotUtf8);
        }
        Ok(Self {
            target: target.as_path().to_path_buf(),
            baseline,
            revision,
            text,
            changes: Vec::new(),
        })
    }

    /// Creates the record of a large file: its baseline and its changes,
    /// oldest first, and no text.
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryError::TargetNotUtf8`] when the target path is not
    /// UTF-8 text.
    pub fn large(
        target: &FileTarget,
        baseline: RecoveryBaseline,
        revision: BufferRevision,
        changes: Vec<RecoveredChange>,
    ) -> Result<Self, RecoveryError> {
        let mut record = Self::new(target, baseline, revision, String::new())?;
        record.changes = changes;
        Ok(record)
    }

    /// Returns the complete canonical target path.
    #[must_use]
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Returns the saved disk baseline.
    #[must_use]
    pub const fn baseline(&self) -> &RecoveryBaseline {
        &self.baseline
    }

    /// Reports whether the record holds the changes of a large file.
    #[must_use]
    pub const fn is_large(&self) -> bool {
        self.baseline.is_large()
    }

    /// Returns the changes of a large file, oldest first. A record of a whole
    /// file holds its text and no change.
    #[must_use]
    pub fn changes(&self) -> &[RecoveredChange] {
        &self.changes
    }

    /// Returns the buffer revision that produced this checkpoint.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the recovered dirty text. A record of a large file holds none.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns whether the current disk text still matches the saved baseline.
    #[must_use]
    pub fn matches_disk(&self, content: Option<&str>) -> bool {
        self.baseline.matches_disk(content)
    }

    /// Encodes this record into its versioned persistence format: the header
    /// and the complete text, then the changes of a large file.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let target = self
            .target
            .to_str()
            .expect("RecoveryRecord::new accepts only UTF-8 target paths")
            .as_bytes();
        let mut bytes =
            Vec::with_capacity(RECOVERY_HEADER_BYTES + target.len() + self.text.len() + 24);
        bytes.extend_from_slice(&RECOVERY_RECORD_MAGIC);
        bytes.extend_from_slice(&RECOVERY_RECORD_VERSION.to_le_bytes());
        write_bytes(&mut bytes, target);
        self.baseline.encode(&mut bytes);
        bytes.extend_from_slice(&self.revision.generation().get().to_le_bytes());
        bytes.extend_from_slice(&self.revision.version().get().to_le_bytes());
        write_bytes(&mut bytes, self.text.as_bytes());
        bytes.extend_from_slice(&content_hash(self.text.as_bytes()).to_le_bytes());
        for change in &self.changes {
            bytes.extend_from_slice(&change.logged().encode());
        }
        bytes
    }

    /// Decodes a record of any path and names `target` in it, for a rename.
    fn decode_for_move(bytes: &[u8], target: &Path) -> Option<Self> {
        let mut reader = Reader::new(bytes);
        reader.take(RECOVERY_RECORD_MAGIC.len() + 4)?;
        let recorded = PathBuf::from(String::from_utf8(reader.bytes()?.to_vec()).ok()?);
        let mut record = Self::decode_of(bytes, &recorded)?.0;
        target.to_str()?;
        record.target = target.to_path_buf();
        Some(record)
    }

    /// Decodes a record only when it belongs to `target`.
    ///
    /// The text replays every valid entry of the log. A damaged entry ends the
    /// log, and the changes in front of it stay.
    #[must_use]
    pub fn decode(bytes: &[u8], target: &FileTarget) -> Option<Self> {
        Self::decode_of(bytes, target.as_path()).map(|(record, _)| record)
    }

    /// Decodes a record and returns the bytes up to its last valid entry.
    fn decode_of(bytes: &[u8], target: &Path) -> Option<(Self, usize)> {
        let mut reader = Reader::new(bytes);
        if reader.take(RECOVERY_RECORD_MAGIC.len())? != RECOVERY_RECORD_MAGIC {
            return None;
        }
        let format = reader.u32()?;
        if format != RECOVERY_RECORD_VERSION && format != RECOVERY_RECORD_VERSION_TEXT {
            return None;
        }
        let recorded_target = PathBuf::from(String::from_utf8(reader.bytes()?.to_vec()).ok()?);
        if recorded_target != target {
            return None;
        }
        let baseline = RecoveryBaseline::decode(&mut reader)?;
        let generation = BufferGeneration::from_number(reader.u64()?);
        let version = BufferVersion::from_number(reader.u64()?);
        let revision = BufferRevision::new(generation, version);
        let text_bytes = reader.bytes()?;
        let recorded_hash = reader.u64()?;
        if recorded_hash != content_hash(text_bytes) {
            return None;
        }
        let text = str::from_utf8(text_bytes).ok()?;
        if baseline.is_large() {
            if format != RECOVERY_RECORD_VERSION || !text.is_empty() {
                return None;
            }
            let collected = large::collect(revision, &mut reader);
            return Some((
                Self {
                    target: recorded_target,
                    baseline,
                    revision: collected.revision,
                    text: String::new(),
                    changes: collected.changes,
                },
                collected.valid_bytes,
            ));
        }
        let replayed = if format == RECOVERY_RECORD_VERSION {
            log::replay(text, revision, &mut reader)
        } else if reader.is_finished() {
            log::Replayed {
                text: text.to_owned(),
                revision,
                valid_bytes: bytes.len(),
            }
        } else {
            return None;
        };
        Some((
            Self {
                target: recorded_target,
                baseline,
                revision: replayed.revision,
                text: replayed.text,
                changes: Vec::new(),
            },
            replayed.valid_bytes,
        ))
    }
}

/// The text of one checkpoint: a cheap snapshot of the buffer text that a
/// worker turns into a record or into one appended change.
#[derive(Debug)]
pub struct RecoveryText {
    target: PathBuf,
    baseline: RecoveryBaseline,
    text: TextBuffer,
    /// The text of a large file at its baseline, which the first change of
    /// its record starts from.
    base: Option<TextBuffer>,
}

impl Clone for RecoveryText {
    fn clone(&self) -> Self {
        Self {
            target: self.target.clone(),
            baseline: self.baseline.clone(),
            text: self.text.snapshot(),
            base: self.base.as_ref().map(TextBuffer::snapshot),
        }
    }
}

impl RecoveryText {
    /// Takes a snapshot of one buffer text for one absolute target.
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryError::TargetNotUtf8`] when the target path is not
    /// UTF-8 text.
    pub fn new(
        target: &FileTarget,
        baseline: RecoveryBaseline,
        text: &TextBuffer,
    ) -> Result<Self, RecoveryError> {
        if target.as_path().to_str().is_none() {
            return Err(RecoveryError::TargetNotUtf8);
        }
        Ok(Self {
            target: target.as_path().to_path_buf(),
            baseline,
            text: text.snapshot(),
            base: None,
        })
    }

    /// Takes a snapshot of the text of a large file and of its text at the
    /// baseline.
    ///
    /// Both read pages through their own page source, so a worker reads the
    /// pages of the change. The record then stores changes only (D-046).
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryError::TargetNotUtf8`] when the target path is not
    /// UTF-8 text.
    pub fn large(
        target: &FileTarget,
        baseline: RecoveryBaseline,
        text: &TextBuffer,
        base: &TextBuffer,
    ) -> Result<Self, RecoveryError> {
        let mut record = Self::new(target, baseline, text)?;
        record.base = Some(base.snapshot());
        Ok(record)
    }

    /// Returns the complete canonical target path.
    #[must_use]
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Returns the saved disk baseline.
    #[must_use]
    pub const fn baseline(&self) -> &RecoveryBaseline {
        &self.baseline
    }

    /// Returns the buffer revision of the snapshot.
    #[must_use]
    pub fn revision(&self) -> BufferRevision {
        self.text.revision()
    }

    /// Returns the text that a save of the snapshot writes.
    ///
    /// # Errors
    ///
    /// Returns [`kvim_core::NotResident`] while a part of the text is not
    /// resident.
    pub fn content(&self) -> TextRead<String> {
        self.text.file_content()
    }

    fn record(&self, content: String) -> RecoveryRecord {
        RecoveryRecord {
            target: self.target.clone(),
            baseline: self.baseline.clone(),
            revision: self.revision(),
            text: content,
            changes: Vec::new(),
        }
    }
}

/// A recovery record could not be written.
#[derive(Debug, Error)]
pub enum RecoveryError {
    /// A part of the checkpoint text is not resident.
    #[error("the recovery text is not resident")]
    NotResident,
    /// The recovery record target is not UTF-8 text.
    #[error("the recovery record target is not UTF-8 text")]
    TargetNotUtf8,
    /// The record path has no parent directory.
    #[error("the recovery record path holds no directory")]
    NoDirectory,
    /// The temporary recovery file could not be written or synchronized.
    #[error("the recovery record could not be written")]
    Write(#[source] io::Error),
    /// The temporary recovery file could not replace the current record.
    #[error("the recovery record could not replace its prior record")]
    Replace(#[source] io::Error),
    /// The current recovery record could not be removed.
    #[error("the recovery record could not be deleted")]
    Delete(#[source] io::Error),
    /// The recovery directory could not be synchronized.
    #[error("the recovery directory could not be synchronized")]
    SyncDirectory(#[source] io::Error),
    /// The lock file of a record name could not be opened.
    #[error("the recovery lock file could not be opened")]
    Lock(#[source] io::Error),
}

/// Returns the path of the first record name under an injected state directory.
#[must_use]
pub fn recovery_record_path(state: &Path, target: &FileTarget) -> PathBuf {
    slot::record_name(state, target.as_path(), 0)
}

/// Reads and validates one recovery record.
///
/// A malformed, interrupted, or mismatched record is ignored. The size of a
/// record has no bound of its own: its log holds the changes since the last
/// save.
#[must_use]
pub fn read_recovery_record(path: &Path, target: &FileTarget) -> Option<RecoveryRecord> {
    let bytes = read_bounded(path, u64::MAX).ok()?;
    RecoveryRecord::decode(&bytes, target)
}

/// Durably deletes one recovery record through an injected record path.
pub fn delete_recovery_record(path: &Path) -> DurableOutcome<(), RecoveryError> {
    let Some(directory) = path.parent() else {
        return DurableOutcome::Unchanged(RecoveryError::NoDirectory);
    };
    match fs::remove_file(path) {
        Ok(()) => match sync_directory(directory) {
            Ok(()) => DurableOutcome::Committed(()),
            Err(source) => DurableOutcome::Indeterminate(Indeterminate::from_operation(
                RecoveryError::SyncDirectory(source),
                Vec::new(),
                vec![path.to_path_buf(), directory.to_path_buf()],
            )),
        },
        Err(source) if source.kind() == io::ErrorKind::NotFound => DurableOutcome::Committed(()),
        Err(source) => DurableOutcome::Unchanged(RecoveryError::Delete(source)),
    }
}

/// Durably replaces one recovery record through an injected record path.
pub fn write_recovery_record(
    path: &Path,
    record: &RecoveryRecord,
) -> DurableOutcome<(), RecoveryError> {
    write_recovery_bytes(path, &record.encode())
}

/// Durably replaces one record with complete record bytes.
fn write_recovery_bytes(path: &Path, bytes: &[u8]) -> DurableOutcome<(), RecoveryError> {
    match write_recovery_record_inner(path, bytes) {
        Ok(()) => DurableOutcome::Committed(()),
        Err(RecoveryWriteFailure::Unchanged(error)) => DurableOutcome::Unchanged(error),
        Err(RecoveryWriteFailure::Indeterminate {
            primary,
            recovery,
            affected,
        }) => DurableOutcome::Indeterminate(Indeterminate::from_operation(
            primary, recovery, affected,
        )),
    }
}

enum RecoveryWriteFailure {
    Unchanged(RecoveryError),
    Indeterminate {
        primary: RecoveryError,
        recovery: Vec<RecoveryFailure>,
        affected: Vec<PathBuf>,
    },
}

fn indeterminate(
    primary: RecoveryError,
    recovery: Vec<RecoveryFailure>,
    affected: Vec<PathBuf>,
) -> RecoveryWriteFailure {
    RecoveryWriteFailure::Indeterminate {
        primary,
        recovery,
        affected,
    }
}

fn write_recovery_record_inner(path: &Path, bytes: &[u8]) -> Result<(), RecoveryWriteFailure> {
    let directory_path = path
        .parent()
        .ok_or(RecoveryWriteFailure::Unchanged(RecoveryError::NoDirectory))?;
    let name = path
        .file_name()
        .ok_or(RecoveryWriteFailure::Unchanged(RecoveryError::NoDirectory))?;
    // `create_dir_all` can create a prefix before it reports an error. It can
    // also create this directory before a later pre-commit failure. Neither
    // case can prove that durable state remained unchanged.
    if let Err(source) = create_private_directories(directory_path) {
        return Err(indeterminate(
            RecoveryError::Write(source),
            Vec::new(),
            vec![directory_path.to_path_buf()],
        ));
    }
    let directory = cap_fs::Dir::open_ambient_dir(directory_path, cap_std::ambient_authority())
        .map_err(|source| {
            indeterminate(
                RecoveryError::Write(source),
                Vec::new(),
                vec![directory_path.to_path_buf()],
            )
        })?;
    let (temporary, mut file, _) =
        create_staging(&directory, StagingMode::Private).map_err(|source| {
            indeterminate(
                RecoveryError::Write(source),
                Vec::new(),
                vec![directory_path.to_path_buf()],
            )
        })?;
    let temporary_path = Path::new(&temporary);
    let temporary_absolute = directory_path.join(&temporary);
    if let Err(source) = fail_at(FailurePoint::RecoveryWrite)
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let recovery = fail_at(FailurePoint::RecoveryCleanup)
            .and_then(|()| directory.remove_file(temporary_path))
            .err()
            .map_or_else(Vec::new, |source| {
                vec![RecoveryFailure::new(
                    temporary_absolute.clone(),
                    RecoveryAction::RemoveTemporary,
                    source,
                )]
            });
        let primary = RecoveryError::Write(source);
        return if recovery.is_empty() {
            Err(indeterminate(
                primary,
                recovery,
                vec![directory_path.to_path_buf()],
            ))
        } else {
            Err(indeterminate(
                primary,
                recovery,
                vec![directory_path.to_path_buf(), temporary_absolute],
            ))
        };
    }
    drop(file);
    if let Err(source) = fail_at(FailurePoint::RecoveryRename)
        .and_then(|()| directory.rename(&temporary, &directory, name))
    {
        let recovery = fail_at(FailurePoint::RecoveryCleanup)
            .and_then(|()| directory.remove_file(temporary_path))
            .err()
            .map_or_else(Vec::new, |source| {
                vec![RecoveryFailure::new(
                    temporary_absolute.clone(),
                    RecoveryAction::RemoveTemporary,
                    source,
                )]
            });
        let primary = RecoveryError::Replace(source);
        return if recovery.is_empty() {
            Err(indeterminate(
                primary,
                recovery,
                vec![directory_path.to_path_buf()],
            ))
        } else {
            Err(indeterminate(
                primary,
                recovery,
                vec![directory_path.to_path_buf(), temporary_absolute],
            ))
        };
    }
    sync_directory(directory_path).map_err(|source| {
        indeterminate(
            RecoveryError::SyncDirectory(source),
            Vec::new(),
            vec![path.to_path_buf(), directory_path.to_path_buf()],
        )
    })
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    let handle = open_directory(path)?;
    directory_synced(handle.sync_all())
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn write_bytes(bytes: &mut Vec<u8>, value: &[u8]) {
    bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
    bytes.extend_from_slice(value);
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    const fn is_finished(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let value = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(value)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u64()?).ok()?;
        self.take(len)
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
