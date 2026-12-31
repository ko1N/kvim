//! The one way to open a file that a repository or the user names.
//!
//! A plain open of a named pipe without a peer blocks until a peer arrives, so
//! it would hold a worker forever. Each open here therefore passes
//! `O_NONBLOCK`, and it checks the kind on the open descriptor, so no other
//! program can change the kind between the check and the use. The flag goes
//! away again before the caller reads or writes.
//!
//! The module also owns the modes of the private state of kvim: the undo files,
//! the recovery records, their lock files, and their directories.

use crate::file;
use crate::file::StagingMode;
use cap_std::fs as cap_fs;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::Path;

use cap_std::fs::{Dir, OpenOptionsExt as _};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::geteuid;

use crate::durable::{FailurePoint, fail_at};

/// The directory of kvim below the state directory.
const STATE_DIRECTORY: &str = "kvim";

/// The mode of a file that holds private state or a private copy.
pub(crate) const PRIVATE_FILE_MODE: u32 = 0o600;

/// The mode of a directory that holds private state.
pub(crate) const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

/// Why an open returned no regular file.
#[derive(Debug)]
pub(crate) enum OpenRefusal {
    /// The path names a directory.
    Directory,
    /// The path names a named pipe, a socket, or a device.
    Special,
    /// The system refused the open.
    Io(io::Error),
}

impl From<OpenRefusal> for io::Error {
    fn from(refusal: OpenRefusal) -> Self {
        match refusal {
            OpenRefusal::Directory => {
                Self::new(io::ErrorKind::IsADirectory, "the path is a directory")
            }
            OpenRefusal::Special => Self::new(
                io::ErrorKind::InvalidInput,
                "the path is not a regular file",
            ),
            OpenRefusal::Io(error) => error,
        }
    }
}

/// The open flags that keep an open from waiting and from taking a terminal.
fn open_flags() -> i32 {
    (OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32
}

/// Opens one regular file below a capability directory without blocking.
pub(crate) fn open_regular(
    directory: &Dir,
    path: &Path,
    options: &mut cap_fs::OpenOptions,
) -> Result<(cap_fs::File, cap_fs::Metadata), OpenRefusal> {
    options.custom_flags(open_flags());
    let file = match directory.open_with(path, options) {
        Ok(file) => file,
        Err(error) => {
            // A socket, and a device without a driver, refuse the open itself.
            return Err(match directory.metadata(path) {
                Ok(metadata) if metadata.is_dir() => OpenRefusal::Directory,
                Ok(metadata) if !metadata.is_file() => OpenRefusal::Special,
                Ok(_) | Err(_) => OpenRefusal::Io(error),
            });
        }
    };
    let metadata = file.metadata().map_err(OpenRefusal::Io)?;
    require_regular(metadata.is_dir(), metadata.is_file())?;
    restore_blocking(&file).map_err(OpenRefusal::Io)?;
    Ok((file, metadata))
}

/// Opens one regular file by an ambient path without blocking.
///
/// The ambient paths are those of the state directory that the caller injects.
pub(crate) fn open_regular_ambient(
    path: &Path,
    options: &mut fs::OpenOptions,
) -> Result<(fs::File, fs::Metadata), OpenRefusal> {
    options.custom_flags(open_flags());
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) => {
            return Err(match fs::metadata(path) {
                Ok(metadata) if metadata.is_dir() => OpenRefusal::Directory,
                Ok(metadata) if !metadata.is_file() => OpenRefusal::Special,
                Ok(_) | Err(_) => OpenRefusal::Io(error),
            });
        }
    };
    let metadata = file.metadata().map_err(OpenRefusal::Io)?;
    require_regular(metadata.is_dir(), metadata.is_file())?;
    restore_blocking(&file).map_err(OpenRefusal::Io)?;
    Ok((file, metadata))
}

fn require_regular(is_directory: bool, is_file: bool) -> Result<(), OpenRefusal> {
    if is_directory {
        Err(OpenRefusal::Directory)
    } else if is_file {
        Ok(())
    } else {
        Err(OpenRefusal::Special)
    }
}

/// Opens one directory by an ambient path, for its synchronization.
///
/// `O_DIRECTORY` refuses every other kind at once, also a named pipe.
pub(crate) fn open_directory(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(open_flags() | OFlags::DIRECTORY.bits() as i32)
        .open(path)
}

/// Removes `O_NONBLOCK`, so a later read or write waits for the data.
fn restore_blocking(file: &impl fd::AsFd) -> io::Result<()> {
    let flags = fcntl_getfl(file)?;
    fcntl_setfl(file, flags.difference(OFlags::NONBLOCK))?;
    Ok(())
}

/// Reads one regular state file of at most `bytes_max` bytes.
///
/// # Errors
///
/// Returns the refusal of the open, the failure of the read, and
/// [`io::ErrorKind::FileTooLarge`] for a longer file.
pub(crate) fn read_bounded(path: &Path, bytes_max: u64) -> io::Result<Vec<u8>> {
    let (file, _) = open_regular_ambient(path, fs::OpenOptions::new().read(true))?;
    let mut bytes = Vec::new();
    file.take(bytes_max.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > bytes_max {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// Accepts a refused change of the mode of an entry that kvim just created,
/// where the refusal loses nothing.
///
/// A file system without file modes gives each entry the mode of its mount,
/// and it can refuse a change, for example to a user that does not own the
/// entry there. kvim creates its files and directories with the `private`
/// mode. A found mode with a permission bit outside `private` therefore shows
/// that the file system ignored the mode of the create, so it has no mode to
/// protect. A found mode that is the asked mode loses nothing either. Every
/// other refusal stays an error, because the entry would be more open or less
/// open than the caller asked. A new file that takes the mode of the umask
/// passes too, and that mode is its final mode.
pub(crate) fn accept_mode(
    change: io::Result<()>,
    found: impl FnOnce() -> io::Result<u32>,
    asked: u32,
    private: u32,
) -> io::Result<()> {
    change.or_else(|refusal| match found() {
        Ok(found) if found & 0o7777 == asked || found & 0o777 & !private != 0 => Ok(()),
        Ok(_) | Err(_) => Err(refusal),
    })
}

/// Closes the state directory of kvim to other users.
///
/// An older version left the files in it readable, and the closed directory
/// protects them. The parent is shared with other programs, so it stays as it
/// is. A directory of another user stays too, and a refusal is no error: kvim
/// creates each new state file for its owner alone.
pub(crate) fn close_state_directory(state: &Path) {
    let Ok(directory) = open_directory(&state.join(STATE_DIRECTORY)) else {
        return;
    };
    let Ok(metadata) = directory.metadata() else {
        return;
    };
    if metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o077 != 0 {
        let _ = directory.set_permissions(fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE));
    }
}

/// Creates each missing directory of `path` for the owner alone.
///
/// A directory that exists keeps its mode, as the state directory of Neovim
/// does, because the user can own that choice. The explicit mode after the
/// create keeps a restrictive umask from locking the owner out.
pub(crate) fn create_private_directories(path: &Path) -> io::Result<()> {
    let missing: Vec<&Path> = path
        .ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.is_dir())
        .collect();
    for directory in missing.into_iter().rev() {
        match fs::DirBuilder::new()
            .mode(PRIVATE_DIRECTORY_MODE)
            .create(directory)
        {
            Ok(()) => accept_mode(
                fail_at(FailurePoint::ModeChange).and_then(|()| {
                    let mode = fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE);
                    fs::set_permissions(directory, mode)
                }),
                || Ok(fs::metadata(directory)?.mode()),
                PRIVATE_DIRECTORY_MODE,
                PRIVATE_DIRECTORY_MODE,
            )?,
            // Another session created it at the same time.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && directory.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Replaces one private state file, which only its owner can read.
///
/// A temporary file beside the target takes the content, and a rename publishes
/// it, so an older file with a wider mode never receives the new content.
pub(crate) fn replace_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let directory = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
    let (temporary, mut file, _) = file::create_staging(&directory, StagingMode::Private)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| directory.rename(&temporary, &directory, name));
    if written.is_err() {
        // A failed removal leaves one private temporary file.
        let _ = directory.remove_file(&temporary);
    }
    written
}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
