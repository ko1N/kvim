//! The real path of a file that the user named, inside or outside the root.
//!
//! The resolution follows each link as the system does, so `..` leaves the real
//! directory and not the typed one. A missing last part stays as typed, because
//! a save creates it. Every function blocks. See `docs/files.md`.

use cap_std::fs as cap_fs;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use kvim_path::{WORKTREE_SYMLINKS_MAX, WorktreeRelativePathError};
use thiserror::Error;

/// Why a named path leads to no file.
#[derive(Debug, Error)]
pub enum NamedPathError {
    /// The path names a directory.
    #[error("the path is a directory")]
    Directory,
    /// The links of the path form a loop, or pass [`WORKTREE_SYMLINKS_MAX`].
    #[error("too many levels of symbolic links")]
    LinkLoop,
    /// A part before the last one is no directory, or `..` follows a missing
    /// part.
    #[error("a target parent is not a directory")]
    NotDirectory,
    /// The path no longer leads to the file that was opened.
    #[error("the path now leads to another file")]
    Replaced,
    /// The path leads into the root and passes the bounds of a contained path.
    #[error("the resolved target is not a valid worktree-relative path")]
    Unsupported(#[source] WorktreeRelativePathError),
    /// The system refused to read a part of the path.
    #[error("the path could not be resolved")]
    Access(#[source] io::Error),
}

/// One part of a path that the walk has not taken yet.
enum Part {
    Root,
    Parent,
    Name(OsString),
}

fn parts(path: &Path) -> impl DoubleEndedIterator<Item = Part> {
    path.components().filter_map(|component| match component {
        Component::RootDir => Some(Part::Root),
        Component::ParentDir => Some(Part::Parent),
        Component::Normal(name) => Some(Part::Name(name.to_os_string())),
        Component::CurDir | Component::Prefix(_) => None,
    })
}

/// Returns the path without a link, `.`, or `..` that one absolute path leads to.
///
/// A link to a missing target leads to that target, and a save creates it.
pub(crate) fn real_path(path: &Path) -> Result<PathBuf, NamedPathError> {
    debug_assert!(path.is_absolute(), "the caller joins the root first");
    let mut pending: VecDeque<Part> = parts(path).collect();
    let mut real = PathBuf::from("/");
    let mut links = 0;
    let mut missing = false;
    while let Some(part) = pending.pop_front() {
        let name = match part {
            Part::Root => {
                real = PathBuf::from("/");
                continue;
            }
            // The system takes no `..` out of a directory that does not exist.
            Part::Parent if missing => return Err(NamedPathError::NotDirectory),
            Part::Parent => {
                real.pop();
                continue;
            }
            Part::Name(name) => name,
        };
        real.push(name);
        if missing {
            continue;
        }
        let metadata = match fs::symlink_metadata(&real) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing = true;
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(NamedPathError::NotDirectory);
            }
            Err(error) => return Err(NamedPathError::Access(error)),
        };
        if metadata.file_type().is_symlink() {
            links += 1;
            if links > WORKTREE_SYMLINKS_MAX {
                return Err(NamedPathError::LinkLoop);
            }
            let target = fs::read_link(&real).map_err(NamedPathError::Access)?;
            real.pop();
            for part in parts(&target).rev() {
                pending.push_front(part);
            }
        } else if !metadata.is_dir() && !pending.is_empty() {
            return Err(NamedPathError::NotDirectory);
        }
    }
    Ok(real)
}

/// The identity of one directory, which a replacement changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

impl DirectoryIdentity {
    /// Reads the identity of the directory that the path names now.
    pub(crate) fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// Opens the real parent directory of a file outside the root.
///
/// The file is reached by its name below this handle alone.
pub(crate) fn open_outside(path: &Path) -> io::Result<(cap_fs::Dir, DirectoryIdentity)> {
    use cap_std::fs::MetadataExt as _;

    let directory = cap_fs::Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    let metadata = directory.dir_metadata()?;
    let identity = DirectoryIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    };
    Ok((directory, identity))
}

#[cfg(test)]
#[path = "named_tests.rs"]
mod tests;
