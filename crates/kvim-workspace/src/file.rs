//! File loading and the staged atomic save.
//!
//! Every function of this file blocks. The caller runs each one on the bounded
//! worker service, never on the terminal event loop. See
//! `docs/responsiveness.md`.
//!
//! The save writes a temporary file beside the target, flushes it, and renames
//! it over the target, so a reader never observes a partial file. A failure at
//! any step leaves the original file and the dirty buffer unchanged. See
//! `docs/files.md`.

use std::ffi::{OsStr, OsString};
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use cap_std::fs::{MetadataExt as _, OpenOptionsExt as _};
use rustix::fs::{Access, AtFlags, accessat};
use rustix::io::Errno;
use thiserror::Error;

use kvim_core::TextBuffer;
use kvim_path::{
    ResolvedTargetState, ResolvedWorktreePath, WorktreeConfinementError, WorktreeRelativePath,
    WorktreeRoot,
};
use kvim_settings::FileSettings;

use crate::durable::{
    DurableOutcome, FailurePoint, Indeterminate, RecoveryAction, RecoveryFailure, directory_synced,
    fail_at,
};
use crate::hash::content_hash;
use crate::open::{
    OpenRefusal, PRIVATE_FILE_MODE, accept_mode, close_state_directory, create_private_directories,
    open_regular,
};

/// The directory of the backup copies below the state directory.
const BACKUP_DIRECTORY: &str = "kvim/backup";

/// The counter that keeps two temporary file names of one process apart.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The observed state of one file.
///
/// kvim records the identity at load time and after every successful save. The
/// save compares the recorded identity with the current identity before it
/// replaces the file, so an external change becomes a typed conflict instead of
/// a silent overwrite.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    /// The file size, in bytes.
    pub len_bytes: u64,
    /// The modification time, or `None` when the platform reports none.
    pub modified: Option<SystemTime>,
}

impl FileIdentity {
    /// Reads the identity from file metadata.
    #[must_use]
    pub fn from_metadata(metadata: &cap_std::fs::Metadata) -> Self {
        Self {
            len_bytes: metadata.len(),
            modified: metadata.modified().ok().map(|time| time.into_std()),
        }
    }

    /// Compares the recorded state of one file with its current state.
    ///
    /// The save asks this question before it overwrites a file, and the reload
    /// asks it before it replaces a buffer, so one rule answers both
    /// directions. kvim reads no file content for the comparison, so the check
    /// stays cheap for a large file. See `docs/files.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_workspace::{FileChange, FileIdentity};
    ///
    /// let recorded = FileIdentity { len_bytes: 12, modified: None };
    /// let grown = FileIdentity { len_bytes: 20, modified: None };
    ///
    /// assert_eq!(FileIdentity::compare(Some(recorded), Some(recorded)), FileChange::Unchanged);
    /// assert_eq!(FileIdentity::compare(Some(recorded), Some(grown)), FileChange::Changed);
    /// assert_eq!(FileIdentity::compare(Some(recorded), None), FileChange::Missing);
    /// // A path that held no file, and holds one now, changed.
    /// assert_eq!(FileIdentity::compare(None, Some(grown)), FileChange::Changed);
    /// ```
    #[must_use]
    pub fn compare(recorded: Option<Self>, current: Option<Self>) -> FileChange {
        match (recorded, current) {
            (Some(recorded), Some(current)) if recorded != current => FileChange::Changed,
            // A file that appeared where kvim observed none is another program's
            // file, not the one that the buffer describes.
            (None, Some(_)) => FileChange::Changed,
            (Some(_), None) => FileChange::Missing,
            (Some(_), Some(_)) | (None, None) => FileChange::Unchanged,
        }
    }
}

/// What happened to one file since kvim recorded its state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileChange {
    /// The file still holds the state that kvim recorded.
    Unchanged,
    /// Another program changed, created, or replaced the file.
    Changed,
    /// The file no longer lies at the path.
    Missing,
}

/// A rejected file open.
#[derive(Debug, Error)]
pub enum OpenError {
    /// The target did not remain confined to its worktree root.
    #[error("the file target is not confined to the worktree")]
    Confinement(#[from] WorktreeConfinementError),
    /// The path names a directory.
    #[error("the path is a directory")]
    Directory,
    /// The path names a device, a socket, or another special file.
    #[error("the path is not a regular file")]
    UnsupportedKind,
    /// The file is larger than the configured maximum file size.
    #[error(
        "{} is more than the {} that one buffer holds",
        size_text(*.bytes),
        size_text(*.max_bytes)
    )]
    TooLarge {
        /// The size of the rejected file, in bytes.
        bytes: u64,
        /// The configured maximum size, in bytes.
        max_bytes: u64,
    },
    /// The file holds bytes that are not UTF-8 text.
    #[error("the file is not UTF-8 text at byte {valid_up_to}")]
    NotUtf8 {
        /// The number of valid bytes before the rejected sequence.
        valid_up_to: usize,
    },
    /// The file could not be read.
    #[error("the file could not be read")]
    Read(#[source] io::Error),
}

/// A rejected file save.
#[derive(Debug, Error)]
pub enum SaveError {
    /// The target did not remain confined to its worktree root.
    #[error("the file target is not confined to the worktree")]
    Confinement(#[from] WorktreeConfinementError),
    /// The path names a directory.
    #[error("the path is a directory")]
    Directory,
    /// The path names a device, a socket, or another special file.
    #[error("the path is not a regular file")]
    UnsupportedKind,
    /// The user has no write permission for the file.
    ///
    /// Only [`SaveIntent::Force`] writes such a file.
    #[error("the file is read-only; use :w! to write it")]
    ReadOnly,
    /// The backup copy of an in-place save could not be written.
    #[error("the backup copy of the file could not be written")]
    Backup(#[source] io::Error),
    /// An in-place save failed after it began to write.
    #[error("the file is only partly written; the old text is in {}", .backup.display())]
    Partial {
        /// The backup copy that holds the old content.
        backup: PathBuf,
        /// The failure of the write.
        #[source]
        source: io::Error,
    },
    /// The file changed after kvim loaded or last saved it.
    #[error("the file changed on disk; the buffer keeps every unsaved change")]
    Conflict {
        /// The state that the save found. A save with this state as its
        /// expected identity replaces exactly this content (D-009).
        found: FileIdentity,
    },
    /// A save to a named path found a file there.
    #[error("the file exists")]
    Exists,
    /// A save to a named path found another buffer that holds the file.
    #[error("the file is loaded in another buffer")]
    LoadedElsewhere,
    /// The target path holds no parent directory.
    #[error("the target path holds no directory")]
    NoDirectory,
    /// The temporary file or the target file could not be written.
    #[error("the file could not be written")]
    Write(#[source] io::Error),
    /// The temporary file could not replace the target file.
    #[error("the temporary file could not replace the target")]
    Replace(#[source] io::Error),
}

/// Which refusals one save passes over.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SaveIntent {
    /// A plain `:w`. It refuses a file that changed on disk, and a file that
    /// the user cannot write.
    #[default]
    Checked,
    /// `:w!`. It writes a changed file and a read-only file, and it keeps the
    /// mode of the file. It also writes in place without a backup copy when
    /// no backup copy can be made, as Neovim does.
    Force,
}

/// Returns one size in the largest unit that keeps it at one or more.
///
/// The value rounds up to one decimal place, so a size above a bound never
/// reads like the bound.
fn size_text(bytes: u64) -> String {
    let units = [(1_u64 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")];
    let Some((unit, name)) = units.into_iter().find(|(unit, _)| bytes >= *unit) else {
        return format!("{bytes} bytes");
    };
    let tenths = (u128::from(bytes) * 10).div_ceil(u128::from(unit));
    match tenths % 10 {
        0 => format!("{} {name}", tenths / 10),
        rest => format!("{}.{rest} {name}", tenths / 10),
    }
}

/// One file that the worker read.
#[derive(Debug)]
pub struct LoadedFile {
    /// The complete file text.
    pub text: String,
    /// The validated root and canonical contained target.
    pub target: FileTarget,
    /// The observed file state, or `None` while the path holds no file yet.
    pub identity: Option<FileIdentity>,
}

/// The canonical identity of one loaded or new worktree file.
///
/// Equality includes both the canonical root and the contained target. Equal
/// relative paths under different roots are different file identities.
#[derive(Clone, Debug)]
pub struct FileTarget {
    root: Arc<WorktreeRoot>,
    relative: WorktreeRelativePath,
    absolute: PathBuf,
}

impl FileTarget {
    pub(crate) fn resolved(root: Arc<WorktreeRoot>, relative: WorktreeRelativePath) -> Self {
        let absolute = root.as_path().join(relative.as_path());
        Self {
            root,
            relative,
            absolute,
        }
    }

    /// Returns the canonical worktree root of this target.
    #[must_use]
    pub fn root(&self) -> &WorktreeRoot {
        &self.root
    }

    pub(crate) fn root_handle(&self) -> Arc<WorktreeRoot> {
        Arc::clone(&self.root)
    }

    /// Returns the canonical contained path of this target.
    #[must_use]
    pub const fn relative_path(&self) -> &WorktreeRelativePath {
        &self.relative
    }

    /// Returns the canonical absolute display path of this target.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.absolute
    }

    pub(crate) fn retarget(&self, path: &Path) -> Option<Self> {
        let relative = path.strip_prefix(self.root.as_path()).ok()?;
        let relative = WorktreeRelativePath::new(relative).ok()?;
        Some(Self::resolved(Arc::clone(&self.root), relative))
    }
}

impl PartialEq for FileTarget {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.relative == other.relative
    }
}

impl Eq for FileTarget {}

impl Hash for FileTarget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.root.hash(state);
        self.relative.hash(state);
    }
}

/// Reads one file into memory.
///
/// A path that holds no file is not a failure. The result then carries an empty
/// text and no identity, so the editor opens a new file.
///
/// # Errors
///
/// Returns [`OpenError`] for a directory, a special file, an oversized file, a
/// file that is not UTF-8 text, and an unreadable file.
pub fn load(
    root: &Arc<WorktreeRoot>,
    path: &WorktreeRelativePath,
    files: &FileSettings,
) -> Result<LoadedFile, OpenError> {
    let resolved = root.resolve(path)?;
    let target = FileTarget::resolved(Arc::clone(root), resolved.path().clone());
    if resolved.state() == ResolvedTargetState::Missing {
        root.revalidate(path, &resolved)?;
        return Ok(LoadedFile {
            text: String::new(),
            target,
            identity: None,
        });
    }
    let (mut file, metadata) = open_regular(
        root.directory(),
        resolved.path().as_path(),
        cap_std::fs::OpenOptions::new().read(true),
    )
    .map_err(|refusal| match refusal {
        OpenRefusal::Directory => OpenError::Directory,
        OpenRefusal::Special => OpenError::UnsupportedKind,
        OpenRefusal::Io(error) => replaced_or_open_error(error, &resolved),
    })?;
    // Reject the size before the read, so an oversized file never enters memory.
    if metadata.len() > files.max_file_bytes {
        return Err(OpenError::TooLarge {
            bytes: metadata.len(),
            max_bytes: files.max_file_bytes,
        });
    }

    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(files.max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(OpenError::Read)?;
    // The file can grow between the metadata read and the content read.
    if bytes.len() as u64 > files.max_file_bytes {
        return Err(OpenError::TooLarge {
            bytes: file
                .metadata()
                .map_err(OpenError::Read)?
                .len()
                .max(bytes.len() as u64),
            max_bytes: files.max_file_bytes,
        });
    }
    let identity = FileIdentity::from_metadata(&metadata);
    let descriptor_identity =
        FileIdentity::from_metadata(&file.metadata().map_err(OpenError::Read)?);
    if descriptor_identity != identity {
        return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
    }
    root.revalidate(path, &resolved)?;
    let path_metadata = root
        .directory()
        .metadata(resolved.path().as_path())
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                OpenError::Confinement(WorktreeConfinementError::Replaced)
            } else {
                OpenError::Read(error)
            }
        })?;
    if FileIdentity::from_metadata(&path_metadata) != descriptor_identity {
        return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
    }
    let text = String::from_utf8(bytes).map_err(|error| OpenError::NotUtf8 {
        valid_up_to: error.utf8_error().valid_up_to(),
    })?;
    Ok(LoadedFile {
        text,
        target,
        identity: Some(identity),
    })
}

/// Reads the current state of one file without reading its content.
///
/// A path that holds no file is not a failure. The result is then `None`, which
/// [`FileIdentity::compare`] reads as a missing file.
///
/// The call blocks. Run it on the bounded worker service only.
///
/// # Errors
///
/// Returns [`OpenError::Read`] when the metadata read failed for another reason
/// than a missing file.
pub fn identity(target: &FileTarget) -> Result<Option<FileIdentity>, OpenError> {
    let resolved = validate_stored_target(target)?;
    match target
        .root()
        .directory()
        .metadata(resolved.path().as_path())
    {
        Ok(metadata) => Ok(Some(FileIdentity::from_metadata(&metadata))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(OpenError::Read(error)),
    }
}

/// The outcome of one successful save.
#[derive(Debug)]
pub struct SavedFile {
    /// The canonical contained target that the save replaced.
    pub target: FileTarget,
    /// The observed state of the new file.
    pub identity: FileIdentity,
}

/// Replaces one file with the buffer content.
///
/// The `expected` identity is the state that kvim observed at load time or
/// after the last save. A different current state is a conflict, so the save
/// changes nothing. [`SaveIntent`] states which refusals the save passes over.
///
/// A file with several hard links, a file whose owner or group a new file
/// cannot take, and a file in a directory that refuses writes, is written in
/// place after a backup copy. Every other file is replaced by a rename. The
/// backup copy lies beside the file, or below `state_directory` when the
/// directory of the file takes none.
///
/// # Errors
///
/// Returns [`SaveError::Conflict`] for an external change,
/// [`SaveError::ReadOnly`] for a file without write permission, and the write
/// or replace failure. An unchanged outcome leaves the original file as it was.
pub fn save(
    target: &FileTarget,
    content: &str,
    expected: Option<FileIdentity>,
    intent: SaveIntent,
    files: &FileSettings,
    state_directory: Option<&Path>,
) -> DurableOutcome<SavedFile, SaveError> {
    let notice = WriteNotice::default();
    save_noting(
        target,
        content,
        expected,
        intent,
        files,
        state_directory,
        &notice,
    )
}

/// What the worker of one write tells a caller that no longer waits for it.
///
/// The worker fills the backup copy before it changes the target, and it fills
/// the end when the write is over. A caller that gives up a write can therefore
/// name the copy and learn whether the write finished (D-024). Two values are
/// equal when they belong to one write.
#[derive(Clone, Debug, Default)]
pub struct WriteNotice(Arc<WriteFacts>);

#[derive(Debug, Default)]
struct WriteFacts {
    backup: OnceLock<PathBuf>,
    end: OnceLock<WriteEnd>,
}

/// How one write ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteEnd {
    /// The target holds the requested text.
    Committed,
    /// The target holds what it held before.
    NotWritten,
    /// Nothing proves what the target holds.
    Unknown,
}

impl WriteNotice {
    /// Returns the path of the backup copy, when the write made one.
    #[must_use]
    pub fn backup(&self) -> Option<&Path> {
        self.0.backup.get().map(PathBuf::as_path)
    }

    /// Records the backup copy, as the write in place does.
    #[doc(hidden)]
    pub fn record_backup(&self, path: PathBuf) {
        let _first = self.0.backup.set(path);
    }

    /// Returns how the write ended, or `None` while it runs or before it starts.
    #[must_use]
    pub fn end(&self) -> Option<WriteEnd> {
        self.0.end.get().copied()
    }

    /// Records that the request ended before it wrote.
    pub(crate) fn not_written(&self) {
        let _first = self.0.end.set(WriteEnd::NotWritten);
    }

    /// Records the first end of the write.
    pub(crate) fn finish<T, E>(&self, outcome: &DurableOutcome<T, E>) {
        let end = match outcome {
            DurableOutcome::Committed(_) => WriteEnd::Committed,
            DurableOutcome::Unchanged(_) => WriteEnd::NotWritten,
            DurableOutcome::Indeterminate(_) => WriteEnd::Unknown,
        };
        let _first = self.0.end.set(end);
    }
}

impl PartialEq for WriteNotice {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WriteNotice {}

/// [`save`], which also reports to the notice of the caller.
pub(crate) fn save_noting(
    target: &FileTarget,
    content: &str,
    expected: Option<FileIdentity>,
    intent: SaveIntent,
    files: &FileSettings,
    state_directory: Option<&Path>,
    notice: &WriteNotice,
) -> DurableOutcome<SavedFile, SaveError> {
    let outcome = match save_inner(
        target,
        content,
        expected,
        intent,
        files,
        state_directory,
        notice,
    ) {
        Ok(saved) => DurableOutcome::Committed(saved),
        Err(SaveFailure::Unchanged(error)) => DurableOutcome::Unchanged(error),
        Err(SaveFailure::Indeterminate { primary, recovery }) => {
            let mut affected = vec![target.as_path().to_path_buf()];
            if let SaveError::Partial { backup, .. } = &primary {
                affected.push(backup.clone());
            }
            DurableOutcome::Indeterminate(Indeterminate::from_operation(
                primary, recovery, affected,
            ))
        }
    };
    notice.finish(&outcome);
    outcome
}

enum SaveFailure {
    Unchanged(SaveError),
    Indeterminate {
        primary: SaveError,
        recovery: Vec<RecoveryFailure>,
    },
}

impl From<SaveError> for SaveFailure {
    fn from(error: SaveError) -> Self {
        Self::Unchanged(error)
    }
}

fn save_inner(
    target: &FileTarget,
    content: &str,
    expected: Option<FileIdentity>,
    intent: SaveIntent,
    files: &FileSettings,
    state_directory: Option<&Path>,
    notice: &WriteNotice,
) -> Result<SavedFile, SaveFailure> {
    let resolved = validate_stored_target(target).map_err(SaveError::from)?;
    let parent_path = resolved
        .path()
        .as_path()
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = resolved
        .path()
        .as_path()
        .file_name()
        .ok_or(SaveError::NoDirectory)?;
    let parent = target
        .root()
        .directory()
        .open_dir(parent_path)
        .map_err(SaveError::Write)?;
    let existing = match parent.metadata(name) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(SaveError::Write(error).into()),
    };
    let mut writable = true;
    if let Some(metadata) = &existing {
        if metadata.is_dir() {
            return Err(SaveError::Directory.into());
        }
        if !metadata.is_file() {
            return Err(SaveError::UnsupportedKind.into());
        }
        writable = is_writable(&parent, name, metadata.mode()).map_err(SaveError::Write)?;
        if !writable && intent != SaveIntent::Force {
            return Err(SaveError::ReadOnly.into());
        }
    }
    let current = existing.as_ref().map(FileIdentity::from_metadata);
    // An approved overwrite replaces the state that is there now. The later
    // checks still refuse a change that arrives while the save runs.
    let expected = match intent {
        SaveIntent::Checked => {
            require_expected_identity(expected, current)?;
            expected
        }
        SaveIntent::Force => current,
    };
    let job = Job {
        target,
        resolved: &resolved,
        directory: &parent,
        name,
        content,
        existing: existing.as_ref(),
        expected,
        intent,
        state_directory,
        notice,
    };

    if !files.atomic_save {
        write_in_place(&job, Backup::Off)?;
    } else {
        let linked = existing
            .as_ref()
            .is_some_and(|metadata| metadata.nlink() > 1);
        let replacement = if linked {
            Replacement::NeedsInPlace
        } else {
            write_staged(&job, writable)?
        };
        if replacement == Replacement::NeedsInPlace {
            write_in_place(&job, Backup::Keep)?;
        }
    }
    // The recovery record goes after this outcome, so the new name must be
    // durable before the save counts as committed.
    if let Err(source) = sync_directory(&parent) {
        return Err(SaveFailure::Indeterminate {
            primary: SaveError::Write(source),
            recovery: Vec::new(),
        });
    }
    if let Err(source) = fail_at(FailurePoint::SaveAfterRename) {
        return Err(SaveFailure::Indeterminate {
            primary: SaveError::Write(source),
            recovery: Vec::new(),
        });
    }
    let metadata = parent
        .metadata(name)
        .map_err(|source| SaveFailure::Indeterminate {
            primary: SaveError::Write(source),
            recovery: Vec::new(),
        })?;
    Ok(SavedFile {
        target: target.clone(),
        identity: FileIdentity::from_metadata(&metadata),
    })
}

/// Makes the entries of one directory durable.
///
/// The directory handle of the capability cannot synchronize on every
/// platform, so the call opens the directory again for reading.
#[cfg(unix)]
fn sync_directory(directory: &cap_std::fs::Dir) -> io::Result<()> {
    let handle = directory.open(".")?;
    directory_synced(fail_at(FailurePoint::SaveDirectorySync).and_then(|()| handle.sync_all()))
}

#[cfg(not(unix))]
fn sync_directory(_directory: &cap_std::fs::Dir) -> io::Result<()> {
    Ok(())
}

/// The checked input of one write.
struct Job<'a> {
    target: &'a FileTarget,
    resolved: &'a ResolvedWorktreePath,
    directory: &'a cap_std::fs::Dir,
    name: &'a OsStr,
    content: &'a str,
    existing: Option<&'a cap_std::fs::Metadata>,
    expected: Option<FileIdentity>,
    intent: SaveIntent,
    state_directory: Option<&'a Path>,
    notice: &'a WriteNotice,
}

impl Job<'_> {
    /// Confirms that the target and its file are still those that the save
    /// checked.
    fn revalidate(&self) -> Result<(), SaveError> {
        self.target
            .root()
            .revalidate(self.target.relative_path(), self.resolved)?;
        current_identity(self.directory, self.name)
            .map_err(SaveError::Write)
            .and_then(|current| require_expected_identity(self.expected, current))
    }
}

/// How a staged replacement ended without a failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Replacement {
    /// The new file has the target name.
    Done,
    /// A new file cannot take the owner and group of the target, or the
    /// directory takes no new file. Only a write in place saves the content.
    /// Nothing changed.
    NeedsInPlace,
}

/// Writes the content beside the target and renames it over the target.
///
/// The temporary file is private until it holds the complete content. It then
/// takes the mode of the replaced file, or the mode that the umask gives a new
/// file, before the rename.
fn write_staged(job: &Job<'_>, writable: bool) -> Result<Replacement, SaveFailure> {
    let mode = if job.existing.is_some() {
        StagingMode::Private
    } else {
        StagingMode::Ordinary
    };
    let (temporary, mut file, new_mode) = match create_staging(job.directory, mode) {
        Ok(staged) => staged,
        Err(error)
            if job.existing.is_some()
                && matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                ) =>
        {
            return Ok(Replacement::NeedsInPlace);
        }
        Err(error) => return Err(SaveError::Write(error).into()),
    };
    let prepared = take_owner(&file, job.existing).and_then(|owner| {
        // A forced save of a file that the user cannot write replaces it,
        // also when the owner changes, as Neovim does.
        if owner == Owner::Differs && writable {
            return Ok(Replacement::NeedsInPlace);
        }
        write_temporary(&mut file, job.content, job.existing, new_mode)?;
        job.revalidate()?;
        job.directory
            .rename(&temporary, job.directory, job.name)
            .map_err(SaveError::Replace)?;
        Ok(Replacement::Done)
    });
    drop(file);
    if matches!(prepared, Ok(Replacement::Done)) {
        return Ok(Replacement::Done);
    }
    let recovery = remove_temporary(job.directory, Path::new(&temporary), job.target);
    match prepared {
        Ok(replacement) if recovery.is_empty() => Ok(replacement),
        Ok(_) => Err(SaveFailure::Indeterminate {
            primary: SaveError::Write(io::Error::other("the temporary file stayed")),
            recovery,
        }),
        Err(error) if recovery.is_empty() => Err(SaveFailure::Unchanged(error)),
        Err(error) => Err(SaveFailure::Indeterminate {
            primary: error,
            recovery,
        }),
    }
}

/// Whether the staged file has the owner and group of the replaced file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Owner {
    Kept,
    Differs,
}

/// Gives the staged file the owner and group of the replaced file.
///
/// A new owner or group would let other users read a private file.
fn take_owner(
    file: &cap_std::fs::File,
    existing: Option<&cap_std::fs::Metadata>,
) -> Result<Owner, SaveError> {
    let Some(existing) = existing else {
        return Ok(Owner::Kept);
    };
    let staged = file.metadata().map_err(SaveError::Write)?;
    if staged.uid() == existing.uid() && staged.gid() == existing.gid() {
        return Ok(Owner::Kept);
    }
    Ok(
        match fchown(file, Some(existing.uid()), Some(existing.gid())) {
            Ok(()) => Owner::Kept,
            // The system refused the change, so only a write in place keeps them.
            Err(_) => Owner::Differs,
        },
    )
}

/// Whether a write in place first copies the old content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Backup {
    /// The atomic save setting is off.
    Off,
    /// The save keeps the file itself, with its links and its owner.
    Keep,
}

/// Writes the content into the file itself, so it keeps its links, its owner,
/// and its group, and needs no new entry in its directory.
///
/// The write is not atomic. The backup copy is durable before the first byte
/// of the target changes, and it stays when the write fails or the process
/// stops.
fn write_in_place(job: &Job<'_>, backup: Backup) -> Result<(), SaveFailure> {
    job.revalidate()?;
    let copy = match (backup, job.existing) {
        (Backup::Keep, Some(_)) => match keep_backup(job) {
            Ok(copy) => Some(copy),
            Err(_) if job.intent == SaveIntent::Force => None,
            Err(error) => return Err(SaveError::Backup(error).into()),
        },
        (Backup::Off, _) | (Backup::Keep, None) => None,
    };
    if let Some(copy) = &copy {
        // Set once: one job makes one copy.
        job.notice.record_backup(copy.path.clone());
    }
    // Only a forced save reaches a file without the write bit of its owner.
    let read_only = job
        .existing
        .map(|metadata| metadata.mode() & 0o7777)
        .filter(|mode| job.intent == SaveIntent::Force && mode & 0o200 == 0);
    let written = match read_only {
        Some(mode) => set_mode_at(job, mode | 0o200)
            .map_err(|error| SaveError::Write(error).into())
            .and_then(|()| {
                let written = overwrite(job);
                match set_mode_at(job, mode) {
                    Ok(()) => written,
                    Err(error) => Err(SaveFailure::Indeterminate {
                        primary: SaveError::Write(error),
                        recovery: Vec::new(),
                    }),
                }
            }),
        None => overwrite(job),
    };
    let Some(copy) = copy else {
        return written;
    };
    match written {
        Ok(()) => {
            let recovery = remove_temporary(&copy.directory, Path::new(&copy.name), job.target);
            if recovery.is_empty() {
                Ok(())
            } else {
                Err(SaveFailure::Indeterminate {
                    primary: SaveError::Write(io::Error::other("the backup copy stayed")),
                    recovery,
                })
            }
        }
        Err(SaveFailure::Unchanged(error)) => {
            // The target holds its old content, so the copy has no use.
            let _ = copy.directory.remove_file(&copy.name);
            Err(SaveFailure::Unchanged(error))
        }
        Err(SaveFailure::Indeterminate { primary, recovery }) => {
            let source = match primary {
                SaveError::Write(source) => source,
                other => io::Error::other(other),
            };
            Err(SaveFailure::Indeterminate {
                primary: SaveError::Partial {
                    backup: copy.path,
                    source,
                },
                recovery,
            })
        }
    }
}

/// One backup copy of the old content.
struct BackupCopy {
    /// The directory that holds the copy.
    directory: cap_std::fs::Dir,
    name: OsString,
    /// The complete path, for the message of a failed write.
    path: PathBuf,
}

/// Copies the old content to a private backup file.
///
/// The copy lies beside the target. A directory that takes no file there sends
/// it below the state directory, as the `backupdir` list of Neovim does.
/// Without a state directory, the failure beside the target stands.
fn keep_backup(job: &Job<'_>) -> io::Result<BackupCopy> {
    keep_beside(job).or_else(|beside| match job.state_directory {
        Some(state) => keep_in_state(job, state),
        None => Err(beside),
    })
}

/// Copies the old content to `<name>~`, the name that Neovim chooses.
///
/// A file that holds that name already stays as it is, and a name of kvim takes
/// its place.
fn keep_beside(job: &Job<'_>) -> io::Result<BackupCopy> {
    let mut named = job.name.to_os_string();
    named.push("~");
    let (name, copy) = match create_temporary(job.directory, Path::new(&named)) {
        Ok(copy) => (named, copy),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidFilename
            ) =>
        {
            create_named(job.directory, "bak")?
        }
        Err(error) => return Err(error),
    };
    let path = job.target.as_path().with_file_name(&name);
    fill_backup(job, job.directory.try_clone()?, name, path, copy)
}

/// Copies the old content below the state directory.
///
/// The name is the hash of the complete target path, as for an undo file. A
/// name that exists holds the old text of an earlier failed save, or of
/// another path with the same hash, so a number makes the next name.
fn keep_in_state(job: &Job<'_>, state: &Path) -> io::Result<BackupCopy> {
    let path = state.join(BACKUP_DIRECTORY);
    create_private_directories(&path)?;
    close_state_directory(state);
    let directory = cap_std::fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
    let hash = content_hash(job.target.as_path().as_os_str().as_encoded_bytes());
    let mut number: u64 = 1;
    loop {
        let name = OsString::from(match number {
            1 => format!("{hash:016x}~"),
            _ => format!("{hash:016x}-{number}~"),
        });
        match create_temporary(&directory, Path::new(&name)) {
            Ok(copy) => {
                let path = path.join(&name);
                return fill_backup(job, directory, name, path, copy);
            }
            // The directory holds finitely many names.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Writes the old content into one new backup file and makes it durable.
fn fill_backup(
    job: &Job<'_>,
    directory: cap_std::fs::Dir,
    name: OsString,
    path: PathBuf,
    mut copy: cap_std::fs::File,
) -> io::Result<BackupCopy> {
    let copied = open_regular(
        job.directory,
        Path::new(job.name),
        cap_std::fs::OpenOptions::new().read(true),
    )
    .map_err(io::Error::from)
    .and_then(|(mut source, _)| io::copy(&mut source, &mut copy))
    .and_then(|_| copy.sync_all())
    .and_then(|()| sync_directory(&directory));
    if let Err(error) = copied {
        // A partial copy protects nothing.
        let _ = directory.remove_file(&name);
        return Err(error);
    }
    Ok(BackupCopy {
        directory,
        name,
        path,
    })
}

/// Sets the permission bits of the target.
fn set_mode_at(job: &Job<'_>, mode: u32) -> io::Result<()> {
    job.directory.set_permissions(
        job.name,
        cap_std::fs::Permissions::from_std(std::fs::Permissions::from_mode(mode)),
    )
}

/// Truncates the target and writes the content into it.
fn overwrite(job: &Job<'_>) -> Result<(), SaveFailure> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create(job.existing.is_none());
    let (mut file, _) =
        open_regular(job.directory, Path::new(job.name), &mut options).map_err(|refusal| {
            match refusal {
                OpenRefusal::Directory => SaveError::Directory,
                OpenRefusal::Special => SaveError::UnsupportedKind,
                OpenRefusal::Io(error) => SaveError::Write(error),
            }
        })?;
    let partial = |source| SaveFailure::Indeterminate {
        primary: SaveError::Write(source),
        recovery: Vec::new(),
    };
    file.set_len(0).map_err(partial)?;
    let bytes = job.content.as_bytes();
    let split = bytes.len().min(1);
    file.write_all(&bytes[..split]).map_err(partial)?;
    fail_at(FailurePoint::SaveDirectPartial).map_err(partial)?;
    file.write_all(&bytes[split..]).map_err(partial)?;
    fail_at(FailurePoint::SaveDirectSync)
        .and_then(|()| file.sync_all())
        .map_err(partial)
}

fn remove_temporary(
    directory: &cap_std::fs::Dir,
    temporary: &Path,
    target: &FileTarget,
) -> Vec<RecoveryFailure> {
    match directory.remove_file(temporary) {
        Ok(()) => Vec::new(),
        Err(source) => vec![RecoveryFailure::new(
            target.as_path().to_path_buf(),
            RecoveryAction::RemoveTemporary,
            source,
        )],
    }
}

/// The mode that a staged file has while it receives its content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StagingMode {
    /// Only the owner can read the file.
    Private,
    /// The file takes the mode that the umask gives a new file. The caller
    /// still receives it private, together with that mode.
    Ordinary,
}

/// Creates one staged file under a free temporary name.
///
/// Returns the name, the private file, and the mode that the file had when the
/// system created it.
pub(super) fn create_staging(
    directory: &cap_std::fs::Dir,
    mode: StagingMode,
) -> io::Result<(OsString, cap_std::fs::File, u32)> {
    let requested = match mode {
        StagingMode::Private => PRIVATE_FILE_MODE,
        StagingMode::Ordinary => 0o666,
    };
    loop {
        let name = temporary_name();
        match create_new(directory, Path::new(&name), requested) {
            Ok(file) => {
                let created = file.metadata()?.mode() & 0o7777;
                // A restrictive umask must not take the access of the owner,
                // and an ordinary file is private until its content is there.
                set_mode(&file, PRIVATE_FILE_MODE)?;
                return Ok((name.into(), file, created));
            }
            // A stopped process with this process number left the name. The
            // counter moves on, and the directory holds finitely many names.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Creates one private file with a name of kvim and the given extension.
fn create_named(
    directory: &cap_std::fs::Dir,
    extension: &str,
) -> io::Result<(OsString, cap_std::fs::File)> {
    loop {
        let name = OsString::from(temporary_name().replace(".tmp", &format!(".{extension}")));
        match create_temporary(directory, Path::new(&name)) {
            Ok(file) => return Ok((name, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Creates one owned private file without following or replacing an entry.
pub(super) fn create_temporary(
    directory: &cap_std::fs::Dir,
    temporary: &Path,
) -> io::Result<cap_std::fs::File> {
    let file = create_new(directory, temporary, PRIVATE_FILE_MODE)?;
    set_mode(&file, PRIVATE_FILE_MODE)?;
    Ok(file)
}

fn create_new(
    directory: &cap_std::fs::Dir,
    path: &Path,
    mode: u32,
) -> io::Result<cap_std::fs::File> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(mode);
    directory.open_with(path, &options)
}

/// Gives one file that kvim just created its mode.
fn set_mode(file: &cap_std::fs::File, mode: u32) -> io::Result<()> {
    accept_mode(
        fail_at(FailurePoint::ModeChange).and_then(|()| {
            let permissions = std::fs::Permissions::from_mode(mode);
            file.set_permissions(cap_std::fs::Permissions::from_std(permissions))
        }),
        || Ok(file.metadata()?.mode()),
        mode,
        PRIVATE_FILE_MODE,
    )
}

/// Writes the staged file, gives it its target mode, and flushes it.
fn write_temporary(
    file: &mut cap_std::fs::File,
    content: &str,
    existing: Option<&cap_std::fs::Metadata>,
    new_mode: u32,
) -> Result<(), SaveError> {
    file.write_all(content.as_bytes())
        .map_err(SaveError::Write)?;
    // The write clears the set-user-ID bit, so the mode comes after it.
    set_mode(
        file,
        existing.map_or(new_mode, |metadata| metadata.mode() & 0o7777),
    )
    .map_err(SaveError::Write)?;
    // The rename must publish complete content, so the bytes reach the device
    // before the rename runs.
    file.sync_all().map_err(SaveError::Write)
}

/// Reports whether the user has write permission for one file, as Neovim does.
///
/// A file without any write bit is read-only, also for a user that the system
/// lets write it.
fn is_writable(directory: &cap_std::fs::Dir, name: &OsStr, mode: u32) -> io::Result<bool> {
    if mode & 0o222 == 0 {
        return Ok(false);
    }
    match accessat(directory, name, Access::WRITE_OK, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(true),
        Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Returns one temporary file name.
///
/// The name holds no part of the target name, so it fits every file system
/// that holds the target (a name can be as long as the system allows). The
/// process identifier and the counter keep two saves and two staged workspace
/// mutations apart. The name starts with a full stop, so the default
/// hidden-entry policy of the file tree keeps it out of view.
pub(super) fn temporary_name() -> String {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".kvim-{}-{counter}.tmp", std::process::id())
}

fn validate_stored_target(
    target: &FileTarget,
) -> Result<ResolvedWorktreePath, WorktreeConfinementError> {
    let resolved = target.root().resolve(target.relative_path())?;
    if resolved.path() != target.relative_path() || resolved.followed_link() {
        return Err(WorktreeConfinementError::Replaced);
    }
    Ok(resolved)
}

fn current_identity(
    directory: &cap_std::fs::Dir,
    name: &std::ffi::OsStr,
) -> Result<Option<FileIdentity>, io::Error> {
    match directory.metadata(name) {
        Ok(metadata) => Ok(Some(FileIdentity::from_metadata(&metadata))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn require_expected_identity(
    expected: Option<FileIdentity>,
    current: Option<FileIdentity>,
) -> Result<(), SaveError> {
    match (FileIdentity::compare(expected, current), current) {
        // A file that another program changed, or that appeared after kvim
        // opened a path without a file, must not be overwritten.
        (FileChange::Changed, Some(found)) => Err(SaveError::Conflict { found }),
        // A file that another program removed carries no content to lose.
        (FileChange::Changed | FileChange::Unchanged | FileChange::Missing, _) => Ok(()),
    }
}

fn replaced_or_open_error(error: io::Error, resolved: &ResolvedWorktreePath) -> OpenError {
    if resolved.state() == ResolvedTargetState::Existing && error.kind() == io::ErrorKind::NotFound
    {
        OpenError::Confinement(WorktreeConfinementError::Replaced)
    } else {
        OpenError::Read(error)
    }
}

/// Returns the file content of one buffer.
///
/// `kvim-core` owns the rule. Each line keeps its own ending, text that is not
/// empty ends with one, and a buffer that holds no line writes no byte. See
/// `docs/text-model.md`.
#[must_use]
pub fn render_content(buffer: &TextBuffer) -> String {
    buffer.file_content()
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;
