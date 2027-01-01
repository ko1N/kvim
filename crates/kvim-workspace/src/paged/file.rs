//! The open file of a large buffer and its positioned reads.

use std::io;
use std::path::Path;
use std::sync::Arc;

use cap_std::fs as cap_fs;
use cap_std::fs::{Dir, FileExt as _};
use kvim_core::{FileOffset, PageNumber};
#[cfg(target_os = "linux")]
use rustix::fs::copy_file_range;
use thiserror::Error;

use crate::file::{FileIdentity, FileNode};
use crate::hash::content_hash;
use crate::open::open_regular;

/// Why the page service returned no page.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum PageReadError {
    /// The file holds fewer bytes of the page than the index recorded.
    #[error("page {page} holds {found} of {expected} bytes; the file is shorter now")]
    ShortRead {
        /// The page.
        page: u64,
        /// The bytes that the index recorded.
        expected: usize,
        /// The bytes that the file holds.
        found: usize,
    },
    /// The bytes of the page differ from the bytes that the index pass read.
    #[error("page {page} changed in the file")]
    Checksum {
        /// The page.
        page: u64,
    },
    /// The request names another file than the open one.
    #[error("the request names another file")]
    OtherFile,
    /// The owner cancelled the read.
    #[error("the read was cancelled")]
    Cancelled,
    /// The system refused the read.
    #[error("page {page} cannot be read: {kind}")]
    Io {
        /// The page.
        page: u64,
        /// The kind of the failure.
        kind: io::ErrorKind,
    },
}

/// Returns the checksum of the bytes of one page.
///
/// It finds a changed page. It is no protection against an attacker.
///
/// # Examples
///
/// ```
/// use kvim_workspace::page_checksum;
///
/// assert_ne!(page_checksum(b"one\n"), page_checksum(b"two\n"));
/// ```
#[must_use]
pub fn page_checksum(bytes: &[u8]) -> u64 {
    content_hash(bytes)
}

/// The open file of one large buffer.
///
/// kvim keeps the descriptor open, so a file that another file replaces at its
/// path still reads the old bytes. A positioned read uses no shared file
/// position, so several workers read one descriptor at the same time.
#[derive(Debug)]
pub struct PagedFile {
    file: cap_fs::File,
    node: FileNode,
}

impl PagedFile {
    /// Opens one regular file below a directory, by the open rule of kvim.
    ///
    /// The call blocks. Run it on a worker only.
    ///
    /// # Errors
    ///
    /// Returns the refusal of the open for a directory, a special file, and an
    /// unreadable file.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::path::Path;
    ///
    /// use cap_std::ambient_authority;
    /// use cap_std::fs::Dir;
    /// use kvim_core::PageNumber;
    /// use kvim_workspace::{PagedFile, page_checksum};
    ///
    /// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
    /// let (file, identity) = PagedFile::open(&directory, Path::new("syslog"))?;
    /// let mut first = vec![0; 16];
    /// let read = file.read_at(PageNumber::new(0).start(), &mut first)?;
    /// println!("{} of {} bytes: {:x}", read, identity.len_bytes, page_checksum(&first[..read]));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn open(directory: &Dir, path: &Path) -> io::Result<(Self, FileIdentity)> {
        let (file, metadata) =
            open_regular(directory, path, cap_fs::OpenOptions::new().read(true))?;
        let identity = FileIdentity::from_metadata(&metadata);
        let node = identity.node;
        Ok((Self { file, node }, identity))
    }

    /// Returns the device and the file number of the open file.
    #[must_use]
    pub const fn node(&self) -> FileNode {
        self.node
    }

    /// Reads the present size and time of the open file.
    ///
    /// # Errors
    ///
    /// Returns the failure of the system call.
    pub fn identity(&self) -> io::Result<FileIdentity> {
        Ok(FileIdentity::from_metadata(&self.file.metadata()?))
    }

    /// Fills `buffer` from one file offset and returns the bytes read.
    ///
    /// The count is smaller than the buffer only at the end of the file.
    ///
    /// # Errors
    ///
    /// Returns the failure of the read.
    pub fn read_at(&self, offset: FileOffset, buffer: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buffer.len() {
            match self
                .file
                .read_at(&mut buffer[filled..], offset.get() + filled as u64)
            {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(filled)
    }

    /// Copies `len` bytes at `offset` to the write position of `out` inside
    /// the system, and returns the copied bytes.
    ///
    /// # Errors
    ///
    /// Returns the refusal of the system. A system without such a copy
    /// returns [`io::ErrorKind::Unsupported`], and the caller copies the
    /// bytes itself.
    pub(crate) fn copy_range_to(
        &self,
        offset: u64,
        len: u64,
        out: &cap_fs::File,
    ) -> io::Result<usize> {
        #[cfg(target_os = "linux")]
        {
            let mut offset = offset;
            let len = usize::try_from(len).unwrap_or(usize::MAX);
            Ok(copy_file_range(
                &self.file,
                Some(&mut offset),
                out,
                None,
                len,
            )?)
        }
        #[cfg(not(target_os = "linux"))]
        {
            // macOS has no call that copies a part of a file.
            let _ = (offset, len, out);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Reads one page and compares it with the length and the checksum that
    /// the page index recorded.
    ///
    /// # Errors
    ///
    /// Returns [`PageReadError::ShortRead`] for a file that is shorter now,
    /// [`PageReadError::Checksum`] for other bytes, and
    /// [`PageReadError::Io`] for a refused read.
    pub fn read_page(
        &self,
        page: PageNumber,
        len: usize,
        checksum: u64,
    ) -> Result<Arc<[u8]>, PageReadError> {
        let mut bytes = vec![0; len];
        let found = self
            .read_at(page.start(), &mut bytes)
            .map_err(|error| PageReadError::Io {
                page: page.get(),
                kind: error.kind(),
            })?;
        if found < len {
            return Err(PageReadError::ShortRead {
                page: page.get(),
                expected: len,
                found,
            });
        }
        if page_checksum(&bytes) != checksum {
            return Err(PageReadError::Checksum { page: page.get() });
        }
        Ok(bytes.into())
    }
}
