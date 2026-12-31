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

use cap_std::fs as cap_fs;
use std::ffi;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use cap_std::fs::{MetadataExt as _, OpenOptionsExt as _};
use rustix::fs::{Access, AtFlags, accessat};
use rustix::io::Errno;
use thiserror::Error;

use kvim_core::{TextBuffer, TextRead};
use kvim_path::{
    FileLocation, ResolvedTargetState, ResolvedWorktreePath, WorktreeConfinementError,
    WorktreeRelativePath, WorktreeRoot,
};
use kvim_settings::FileSettings;

use crate::durable::{
    DurableOutcome, FailurePoint, Indeterminate, RecoveryAction, RecoveryFailure, directory_synced,
    fail_at,
};
use crate::hash::content_hash;
use crate::named::{DirectoryIdentity, NamedPathError, open_outside, real_path};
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
    /// The device and the file number that name the file on its host.
    ///
    /// Another file at the same path has another number while both exist. A
    /// file that replaces this one is therefore another file, also with an
    /// equal size and an equal time, as a copy that keeps the time gives.
    pub node: FileNode,
}

/// The device and the file number of one file.
///
/// The pair names one file among the files that exist at one time. A write in
/// place keeps the pair, and a rename over the path gives another one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FileNode {
    /// The device that holds the file.
    pub device: u64,
    /// The number of the file on that device.
    pub inode: u64,
}

impl FileIdentity {
    /// Reads the identity from file metadata.
    #[must_use]
    pub fn from_metadata(metadata: &cap_fs::Metadata) -> Self {
        Self {
            len_bytes: metadata.len(),
            modified: metadata.modified().ok().map(|time| time.into_std()),
            node: FileNode {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        }
    }

    /// Compares the recorded state of one file with its current state.
    ///
    /// The save asks this question before it overwrites a file, and the reload
    /// asks it before it replaces a buffer, so one rule answers both
    /// directions. kvim reads no file content for the comparison, so the check
    /// stays cheap for a large file. Another file at the path counts as
    /// changed, also with an equal size and time. See `docs/files.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_workspace::{FileChange, FileIdentity, FileNode};
    ///
    /// let node = FileNode { device: 1, inode: 7 };
    /// let recorded = FileIdentity { len_bytes: 12, modified: None, node };
    /// let grown = FileIdentity { len_bytes: 20, modified: None, node };
    /// let replaced = FileIdentity { node: FileNode { device: 1, inode: 8 }, ..recorded };
    ///
    /// assert_eq!(FileIdentity::compare(Some(recorded), Some(recorded)), FileChange::Unchanged);
    /// assert_eq!(FileIdentity::compare(Some(recorded), Some(grown)), FileChange::Changed);
    /// assert_eq!(FileIdentity::compare(Some(recorded), Some(replaced)), FileChange::Changed);
    /// assert_eq!(FileIdentity::compare(Some(recorded), None), FileChange::Missing);
    /// // A path that held no file, and still holds none, did not change.
    /// assert_eq!(FileIdentity::compare(None, None), FileChange::Unchanged);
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
    /// A path that the user named leads to no file.
    #[error(transparent)]
    Named(NamedPathError),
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
    /// A path that the user named leads to no file.
    #[error(transparent)]
    Named(NamedPathError),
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

impl From<NamedPathError> for OpenError {
    fn from(error: NamedPathError) -> Self {
        match error {
            NamedPathError::Directory => Self::Directory,
            NamedPathError::Access(source) => Self::Read(source),
            other => Self::Named(other),
        }
    }
}

impl From<NamedPathError> for SaveError {
    fn from(error: NamedPathError) -> Self {
        match error {
            NamedPathError::Directory => Self::Directory,
            NamedPathError::Access(source) => Self::Write(source),
            other => Self::Named(other),
        }
    }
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

/// The canonical identity of one loaded or new file.
///
/// A file below the worktree root is the root and its contained path. A file
/// outside is its real parent directory and its name. One file has one target:
/// every path that leads into the root gives the first kind. Equal relative
/// paths under different roots are different file identities.
#[derive(Clone, Debug)]
pub struct FileTarget {
    place: Place,
    absolute: PathBuf,
}

/// Where the file of one target lies.
#[derive(Clone, Debug)]
enum Place {
    Inside {
        root: Arc<WorktreeRoot>,
        relative: WorktreeRelativePath,
    },
    /// The directory is the real parent, and each operation opens it anew.
    Outside { directory: PathBuf, name: OsString },
}

impl FileTarget {
    pub(crate) fn resolved(root: Arc<WorktreeRoot>, relative: WorktreeRelativePath) -> Self {
        let absolute = root.as_path().join(relative.as_path());
        Self {
            place: Place::Inside { root, relative },
            absolute,
        }
    }

    /// Returns the target of one real path, which holds no link, no `.`, and no
    /// `..`. A path below the root gives a contained target.
    pub(crate) fn of_real_path(
        root: &Arc<WorktreeRoot>,
        real: PathBuf,
    ) -> Result<Self, NamedPathError> {
        if let Ok(relative) = real.strip_prefix(root.as_path()) {
            if relative.as_os_str().is_empty() {
                return Err(NamedPathError::Directory);
            }
            let relative =
                WorktreeRelativePath::new(relative).map_err(NamedPathError::Unsupported)?;
            return Ok(Self::resolved(Arc::clone(root), relative));
        }
        let (Some(directory), Some(name)) = (real.parent(), real.file_name()) else {
            return Err(NamedPathError::Directory);
        };
        let place = Place::Outside {
            directory: directory.to_path_buf(),
            name: name.to_os_string(),
        };
        Ok(Self {
            place,
            absolute: real,
        })
    }

    /// Returns the root and the contained path, or `None` for a file outside.
    #[must_use]
    pub fn contained(&self) -> Option<(&Arc<WorktreeRoot>, &WorktreeRelativePath)> {
        match &self.place {
            Place::Inside { root, relative } => Some((root, relative)),
            Place::Outside { .. } => None,
        }
    }

    /// Returns the contained path, or `None` for a file outside the root.
    #[must_use]
    pub fn relative_path(&self) -> Option<&WorktreeRelativePath> {
        self.contained().map(|(_, relative)| relative)
    }

    /// Returns how a host names this file.
    #[must_use]
    pub fn location(&self) -> FileLocation {
        match &self.place {
            Place::Inside { relative, .. } => FileLocation::Contained(relative.clone()),
            Place::Outside { .. } => FileLocation::Outside(self.absolute.clone()),
        }
    }

    /// Returns the canonical absolute display path of this target.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.absolute
    }

    /// Returns the contained target of a moved path. A tree operation moves
    /// contained files alone.
    pub(crate) fn retarget(&self, path: &Path) -> Option<Self> {
        let (root, _) = self.contained()?;
        let relative = path.strip_prefix(root.as_path()).ok()?;
        let relative = WorktreeRelativePath::new(relative).ok()?;
        Some(Self::resolved(Arc::clone(root), relative))
    }
}

impl PartialEq for FileTarget {
    fn eq(&self, other: &Self) -> bool {
        match (self.contained(), other.contained()) {
            (Some(left), Some(right)) => left == right,
            (None, None) => self.absolute == other.absolute,
            (Some(_), None) | (None, Some(_)) => false,
        }
    }
}

impl Eq for FileTarget {}

impl Hash for FileTarget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.contained() {
            Some(contained) => contained.hash(state),
            None => self.absolute.hash(state),
        }
    }
}

/// Reads one contained file into memory.
///
/// A path that holds no file is not a failure. The result then carries an empty
/// text and no identity, so the editor opens a new file. No link of the path
/// leads outside the root.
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
    let opened = (root.directory(), resolved.path().as_path());
    let present = resolved.state() == ResolvedTargetState::Existing;
    let content = if present {
        Some(read_content(opened.0, opened.1, files)?)
    } else {
        None
    };
    root.revalidate(path, &resolved)?;
    loaded(target, opened, content)
}

/// Reads the file that a path leads to, also outside the root.
///
/// The path is absolute. A path that leads into the root gives a contained
/// target, which the root capability reads.
///
/// # Errors
///
/// Returns the failures of [`load`], and [`OpenError::Named`] for a path that
/// leads to no file.
pub fn load_named(
    root: &Arc<WorktreeRoot>,
    path: &Path,
    files: &FileSettings,
) -> Result<LoadedFile, OpenError> {
    let target = FileTarget::of_real_path(root, real_path(path)?)?;
    read_target(target, files, || real_path(path).map_err(OpenError::from))
}

impl FileTarget {
    /// Reads the file of one stored target again.
    pub(crate) fn load_target(&self, files: &FileSettings) -> Result<LoadedFile, OpenError> {
        match self.contained() {
            Some((root, relative)) => load(root, relative, files),
            None => read_target(self.clone(), files, || {
                real_path(self.as_path()).map_err(OpenError::from)
            }),
        }
    }

    /// Reads the metadata of the file of one resolved target, or `None` while it
    /// holds no file.
    pub(crate) fn metadata(&self) -> io::Result<Option<cap_fs::Metadata>> {
        let metadata = match &self.place {
            Place::Inside { root, relative } => root.directory().metadata(relative.as_path()),
            Place::Outside { directory, name } => {
                open_outside(directory).and_then(|(handle, _)| handle.metadata(name))
            }
        };
        match metadata {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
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
    pub fn identity(&self) -> Result<Option<FileIdentity>, OpenError> {
        let metadata = match &self.place {
            Place::Inside { root, .. } => {
                let resolved = self.validate_stored_target()?;
                root.directory().metadata(resolved.path().as_path())
            }
            Place::Outside { directory, name } => {
                if real_path(&self.absolute)? != self.absolute {
                    return Err(OpenError::Named(NamedPathError::Replaced));
                }
                open_outside(directory).and_then(|(handle, _)| handle.metadata(name))
            }
        };
        match metadata {
            Ok(metadata) => Ok(Some(FileIdentity::from_metadata(&metadata))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(OpenError::Read(error)),
        }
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
        &self,
        content: &str,
        expected: Option<FileIdentity>,
        intent: SaveIntent,
        files: &FileSettings,
        state_directory: Option<&Path>,
    ) -> DurableOutcome<SavedFile, SaveError> {
        let notice = WriteNotice::default();
        self.save_noting(content, expected, intent, files, state_directory, &notice)
    }

    /// [`FileTarget::save`], which also reports to the notice of the caller.
    pub(crate) fn save_noting(
        &self,
        content: &str,
        expected: Option<FileIdentity>,
        intent: SaveIntent,
        files: &FileSettings,
        state_directory: Option<&Path>,
        notice: &WriteNotice,
    ) -> DurableOutcome<SavedFile, SaveError> {
        let outcome =
            match self.save_inner(content, expected, intent, files, state_directory, notice) {
                Ok(saved) => DurableOutcome::Committed(saved),
                Err(SaveFailure::Unchanged(error)) => DurableOutcome::Unchanged(error),
                Err(SaveFailure::Indeterminate { primary, recovery }) => {
                    let mut affected = vec![self.as_path().to_path_buf()];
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

    fn save_inner(
        &self,
        content: &str,
        expected: Option<FileIdentity>,
        intent: SaveIntent,
        files: &FileSettings,
        state_directory: Option<&Path>,
        notice: &WriteNotice,
    ) -> Result<SavedFile, SaveFailure> {
        let Checked {
            parent,
            name,
            proof,
        } = self.check_target()?;
        let name = name.as_os_str();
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
            target: self,
            proof: &proof,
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
            job.write_in_place(Backup::Off)?;
        } else {
            let linked = existing
                .as_ref()
                .is_some_and(|metadata| metadata.nlink() > 1);
            let replacement = if linked {
                Replacement::NeedsInPlace
            } else {
                job.write_staged(writable)?
            };
            if replacement == Replacement::NeedsInPlace {
                job.write_in_place(Backup::Keep)?;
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
            target: self.clone(),
            identity: FileIdentity::from_metadata(&metadata),
        })
    }

    /// Opens the parent directory of one stored target.
    ///
    /// A target whose path now leads elsewhere is refused, so a save never follows a
    /// link that appeared after the load.
    fn check_target(&self) -> Result<Checked, SaveError> {
        match &self.place {
            Place::Inside { root, .. } => {
                let resolved = self.validate_stored_target()?;
                let path = resolved.path().as_path();
                let parent = path
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let name = path
                    .file_name()
                    .ok_or(SaveError::NoDirectory)?
                    .to_os_string();
                let parent = root
                    .directory()
                    .open_dir(parent)
                    .map_err(SaveError::Write)?;
                Ok(Checked {
                    parent,
                    name,
                    proof: Proof::Inside(resolved),
                })
            }
            Place::Outside { directory, name } => {
                if real_path(&self.absolute)? != self.absolute {
                    return Err(SaveError::Named(NamedPathError::Replaced));
                }
                let (parent, identity) = open_outside(directory).map_err(SaveError::Write)?;
                Ok(Checked {
                    parent,
                    name: name.clone(),
                    proof: Proof::Outside(identity),
                })
            }
        }
    }

    /// Confirms that the path of the target still leads to the checked directory.
    fn recheck_target(&self, proof: &Proof) -> Result<(), SaveError> {
        match (&self.place, proof) {
            (Place::Inside { root, relative }, Proof::Inside(resolved)) => {
                Ok(root.revalidate(relative, resolved)?)
            }
            (Place::Outside { directory, .. }, Proof::Outside(identity)) => {
                let same = real_path(&self.absolute)? == self.absolute
                    && DirectoryIdentity::of(directory).map_err(SaveError::Write)? == *identity;
                if same {
                    Ok(())
                } else {
                    Err(SaveError::Named(NamedPathError::Replaced))
                }
            }
            (Place::Inside { .. }, Proof::Outside(_))
            | (Place::Outside { .. }, Proof::Inside(_)) => {
                unreachable!("check_target makes the proof of the place of its own self")
            }
        }
    }

    fn validate_stored_target(&self) -> Result<ResolvedWorktreePath, WorktreeConfinementError> {
        let Some((root, relative)) = self.contained() else {
            unreachable!("the callers match the place of the self first")
        };
        let resolved = root.resolve(relative)?;
        if resolved.path() != relative || resolved.followed_link() {
            return Err(WorktreeConfinementError::Replaced);
        }
        Ok(resolved)
    }
}

/// Reads one resolved target. `resolve_again` must still lead to it after the
/// read.
fn read_target(
    target: FileTarget,
    files: &FileSettings,
    resolve_again: impl Fn() -> Result<PathBuf, OpenError>,
) -> Result<LoadedFile, OpenError> {
    let outside;
    let opened: Option<(&cap_fs::Dir, &Path)> = match &target.place {
        Place::Inside { root, relative } => Some((root.directory(), relative.as_path())),
        Place::Outside { directory, name } => match open_outside(directory) {
            Ok((handle, _)) => {
                outside = handle;
                Some((&outside, Path::new(name)))
            }
            // A missing directory holds no file, as for a contained path.
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(OpenError::Read(error)),
        },
    };
    let content = match opened {
        Some((directory, name)) => match directory.symlink_metadata(name) {
            Ok(_) => Some(read_content(directory, name, files)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(OpenError::Read(error)),
        },
        None => None,
    };
    if resolve_again()? != target.absolute {
        return Err(OpenError::Named(NamedPathError::Replaced));
    }
    match opened {
        Some(opened) => loaded(target.clone(), opened, content),
        None => Ok(LoadedFile {
            text: String::new(),
            target,
            identity: None,
        }),
    }
}

/// The bytes of one regular file and the state that they were read in.
type Content = (Vec<u8>, FileIdentity);

/// Reads the bytes of one existing regular file, inside the size bound.
fn read_content(
    directory: &cap_fs::Dir,
    path: &Path,
    files: &FileSettings,
) -> Result<Content, OpenError> {
    let (mut file, metadata) = open_regular(directory, path, cap_fs::OpenOptions::new().read(true))
        .map_err(|refusal| match refusal {
            OpenRefusal::Directory => OpenError::Directory,
            OpenRefusal::Special => OpenError::UnsupportedKind,
            // The file was there a moment ago.
            OpenRefusal::Io(error) if error.kind() == io::ErrorKind::NotFound => {
                OpenError::Confinement(WorktreeConfinementError::Replaced)
            }
            OpenRefusal::Io(error) => OpenError::Read(error),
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
    Ok((bytes, identity))
}

/// Confirms that the path still names what was read, and decodes the text.
fn loaded(
    target: FileTarget,
    (directory, path): (&cap_fs::Dir, &Path),
    content: Option<Content>,
) -> Result<LoadedFile, OpenError> {
    let Some((bytes, identity)) = content else {
        return Ok(LoadedFile {
            text: String::new(),
            target,
            identity: None,
        });
    };
    let path_metadata = directory.metadata(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            OpenError::Confinement(WorktreeConfinementError::Replaced)
        } else {
            OpenError::Read(error)
        }
    })?;
    if FileIdentity::from_metadata(&path_metadata) != identity {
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

/// The outcome of one successful save.
#[derive(Debug)]
pub struct SavedFile {
    /// The canonical contained target that the save replaced.
    pub target: FileTarget,
    /// The observed state of the new file.
    pub identity: FileIdentity,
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
    stop: AtomicBool,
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

    /// Asks the worker to stop before the change reaches its commit point.
    ///
    /// A worker that never checks the flag ignores it, and a worker past its
    /// commit point finishes the change.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Release);
    }

    /// Reports whether a caller asked the worker to stop.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.0.stop.load(Ordering::Acquire)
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

/// Makes the entries of one directory durable.
///
/// The directory handle of the capability cannot synchronize on every
/// platform, so the call opens the directory again for reading.
#[cfg(unix)]
fn sync_directory(directory: &cap_fs::Dir) -> io::Result<()> {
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
    proof: &'a Proof,
    directory: &'a cap_fs::Dir,
    name: &'a OsStr,
    content: &'a str,
    existing: Option<&'a cap_fs::Metadata>,
    expected: Option<FileIdentity>,
    intent: SaveIntent,
    state_directory: Option<&'a Path>,
    notice: &'a WriteNotice,
}

impl Job<'_> {
    /// Confirms that the target and its file are still those that the save
    /// checked.
    fn revalidate(&self) -> Result<(), SaveError> {
        self.target.recheck_target(self.proof)?;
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

impl Job<'_> {
    /// Writes the content beside the target and renames it over the target.
    ///
    /// The temporary file is private until it holds the complete content. It then
    /// takes the mode of the replaced file, or the mode that the umask gives a new
    /// file, before the rename.
    fn write_staged(&self, writable: bool) -> Result<Replacement, SaveFailure> {
        let mode = if self.existing.is_some() {
            StagingMode::Private
        } else {
            StagingMode::Ordinary
        };
        let (temporary, mut file, new_mode) = match create_staging(self.directory, mode) {
            Ok(staged) => staged,
            Err(error)
                if self.existing.is_some()
                    && matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                    ) =>
            {
                return Ok(Replacement::NeedsInPlace);
            }
            Err(error) => return Err(SaveError::Write(error).into()),
        };
        let prepared = take_owner(&file, self.existing).and_then(|owner| {
            // A forced save of a file that the user cannot write replaces it,
            // also when the owner changes, as Neovim does.
            if owner == Owner::Differs && writable {
                return Ok(Replacement::NeedsInPlace);
            }
            write_temporary(&mut file, self.content, self.existing, new_mode)?;
            self.revalidate()?;
            self.directory
                .rename(&temporary, self.directory, self.name)
                .map_err(SaveError::Replace)?;
            Ok(Replacement::Done)
        });
        drop(file);
        if matches!(prepared, Ok(Replacement::Done)) {
            return Ok(Replacement::Done);
        }
        let recovery = remove_temporary(self.directory, Path::new(&temporary), self.target);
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

    /// Writes the content into the file itself, so it keeps its links, its owner,
    /// and its group, and needs no new entry in its directory.
    ///
    /// The write is not atomic. The backup copy is durable before the first byte
    /// of the target changes, and it stays when the write fails or the process
    /// stops.
    fn write_in_place(&self, backup: Backup) -> Result<(), SaveFailure> {
        self.revalidate()?;
        let copy = match (backup, self.existing) {
            (Backup::Keep, Some(_)) => match self.keep_backup() {
                Ok(copy) => Some(copy),
                Err(_) if self.intent == SaveIntent::Force => None,
                Err(error) => return Err(SaveError::Backup(error).into()),
            },
            (Backup::Off, _) | (Backup::Keep, None) => None,
        };
        if let Some(copy) = &copy {
            // Set once: one self makes one copy.
            self.notice.record_backup(copy.path.clone());
        }
        // Only a forced save reaches a file without the write bit of its owner.
        let read_only = self
            .existing
            .map(|metadata| metadata.mode() & 0o7777)
            .filter(|mode| self.intent == SaveIntent::Force && mode & 0o200 == 0);
        let written = match read_only {
            Some(mode) => self
                .set_mode_at(mode | 0o200)
                .map_err(|error| SaveError::Write(error).into())
                .and_then(|()| {
                    let written = self.overwrite();
                    match self.set_mode_at(mode) {
                        Ok(()) => written,
                        Err(error) => Err(SaveFailure::Indeterminate {
                            primary: SaveError::Write(error),
                            recovery: Vec::new(),
                        }),
                    }
                }),
            None => self.overwrite(),
        };
        let Some(copy) = copy else {
            return written;
        };
        match written {
            Ok(()) => {
                let recovery =
                    remove_temporary(&copy.directory, Path::new(&copy.name), self.target);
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

    /// Copies the old content to a private backup file.
    ///
    /// The copy lies beside the target. A directory that takes no file there sends
    /// it below the state directory, as the `backupdir` list of Neovim does.
    /// Without a state directory, the failure beside the target stands.
    fn keep_backup(&self) -> io::Result<BackupCopy> {
        self.keep_beside()
            .or_else(|beside| match self.state_directory {
                Some(state) => self.keep_in_state(state),
                None => Err(beside),
            })
    }

    /// Copies the old content to `<name>~`, the name that Neovim chooses.
    ///
    /// A file that holds that name already stays as it is, and a name of kvim takes
    /// its place.
    fn keep_beside(&self) -> io::Result<BackupCopy> {
        let mut named = self.name.to_os_string();
        named.push("~");
        let (name, copy) = match create_temporary(self.directory, Path::new(&named)) {
            Ok(copy) => (named, copy),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidFilename
                ) =>
            {
                create_named(self.directory, "bak")?
            }
            Err(error) => return Err(error),
        };
        let path = self.target.as_path().with_file_name(&name);
        self.fill_backup(self.directory.try_clone()?, name, path, copy)
    }

    /// Copies the old content below the state directory.
    ///
    /// The name is the hash of the complete target path, as for an undo file. A
    /// name that exists holds the old text of an earlier failed save, or of
    /// another path with the same hash, so a number makes the next name.
    fn keep_in_state(&self, state: &Path) -> io::Result<BackupCopy> {
        let path = state.join(BACKUP_DIRECTORY);
        create_private_directories(&path)?;
        close_state_directory(state);
        let directory = cap_fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
        let hash = content_hash(self.target.as_path().as_os_str().as_encoded_bytes());
        let mut number: u64 = 1;
        loop {
            let name = OsString::from(match number {
                1 => format!("{hash:016x}~"),
                _ => format!("{hash:016x}-{number}~"),
            });
            match create_temporary(&directory, Path::new(&name)) {
                Ok(copy) => {
                    let path = path.join(&name);
                    return self.fill_backup(directory, name, path, copy);
                }
                // The directory holds finitely many names.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
                Err(error) => return Err(error),
            }
        }
    }

    /// Writes the old content into one new backup file and makes it durable.
    fn fill_backup(
        &self,
        directory: cap_fs::Dir,
        name: OsString,
        path: PathBuf,
        mut copy: cap_fs::File,
    ) -> io::Result<BackupCopy> {
        let copied = open_regular(
            self.directory,
            Path::new(self.name),
            cap_fs::OpenOptions::new().read(true),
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
    fn set_mode_at(&self, mode: u32) -> io::Result<()> {
        self.directory.set_permissions(
            self.name,
            cap_fs::Permissions::from_std(fs::Permissions::from_mode(mode)),
        )
    }

    /// Truncates the target and writes the content into it.
    fn overwrite(&self) -> Result<(), SaveFailure> {
        let mut options = cap_fs::OpenOptions::new();
        options.write(true).create(self.existing.is_none());
        let (mut file, _) = open_regular(self.directory, Path::new(self.name), &mut options)
            .map_err(|refusal| match refusal {
                OpenRefusal::Directory => SaveError::Directory,
                OpenRefusal::Special => SaveError::UnsupportedKind,
                OpenRefusal::Io(error) => SaveError::Write(error),
            })?;
        let partial = |source| SaveFailure::Indeterminate {
            primary: SaveError::Write(source),
            recovery: Vec::new(),
        };
        file.set_len(0).map_err(partial)?;
        let bytes = self.content.as_bytes();
        let split = bytes.len().min(1);
        file.write_all(&bytes[..split]).map_err(partial)?;
        fail_at(FailurePoint::SaveDirectPartial).map_err(partial)?;
        file.write_all(&bytes[split..]).map_err(partial)?;
        fail_at(FailurePoint::SaveDirectSync)
            .and_then(|()| file.sync_all())
            .map_err(partial)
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
    file: &cap_fs::File,
    existing: Option<&cap_fs::Metadata>,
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

/// One backup copy of the old content.
struct BackupCopy {
    /// The directory that holds the copy.
    directory: cap_fs::Dir,
    name: OsString,
    /// The complete path, for the message of a failed write.
    path: PathBuf,
}

fn remove_temporary(
    directory: &cap_fs::Dir,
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
    directory: &cap_fs::Dir,
    mode: StagingMode,
) -> io::Result<(OsString, cap_fs::File, u32)> {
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
fn create_named(directory: &cap_fs::Dir, extension: &str) -> io::Result<(OsString, cap_fs::File)> {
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
    directory: &cap_fs::Dir,
    temporary: &Path,
) -> io::Result<cap_fs::File> {
    let file = create_new(directory, temporary, PRIVATE_FILE_MODE)?;
    set_mode(&file, PRIVATE_FILE_MODE)?;
    Ok(file)
}

fn create_new(directory: &cap_fs::Dir, path: &Path, mode: u32) -> io::Result<cap_fs::File> {
    let mut options = cap_fs::OpenOptions::new();
    options.write(true).create_new(true).mode(mode);
    directory.open_with(path, &options)
}

/// Gives one file that kvim just created its mode.
fn set_mode(file: &cap_fs::File, mode: u32) -> io::Result<()> {
    accept_mode(
        fail_at(FailurePoint::ModeChange).and_then(|()| {
            let permissions = fs::Permissions::from_mode(mode);
            file.set_permissions(cap_fs::Permissions::from_std(permissions))
        }),
        || Ok(file.metadata()?.mode()),
        mode,
        PRIVATE_FILE_MODE,
    )
}

/// Writes the staged file, gives it its target mode, and flushes it.
fn write_temporary(
    file: &mut cap_fs::File,
    content: &str,
    existing: Option<&cap_fs::Metadata>,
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
fn is_writable(directory: &cap_fs::Dir, name: &OsStr, mode: u32) -> io::Result<bool> {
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
    format!(".kvim-{}-{counter}.tmp", process::id())
}

/// The opened parent directory of one target, and what proves it later.
struct Checked {
    parent: cap_fs::Dir,
    name: OsString,
    proof: Proof,
}

/// What the parent directory of a save must still be before the write.
enum Proof {
    Inside(ResolvedWorktreePath),
    Outside(DirectoryIdentity),
}

fn current_identity(
    directory: &cap_fs::Dir,
    name: &ffi::OsStr,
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

/// Returns the file content of one buffer.
///
/// `kvim-core` owns the rule. Each line keeps its own ending, text that is not
/// empty ends with one, and a buffer that holds no line writes no byte. See
/// `docs/text-model.md`. The read fails for a line that is not resident.
pub fn render_content(buffer: &TextBuffer) -> TextRead<String> {
    buffer.file_content()
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;
