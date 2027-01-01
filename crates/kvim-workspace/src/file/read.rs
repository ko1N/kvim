//! The read of one whole file, in pages, with its progress.
//!
//! A whole file is at most the large-file threshold. The worker reads it page
//! by page and counts the bytes, so the wait notice of the event loop can
//! show a percent. See `docs/large-files.md`.

use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs as cap_fs;

use kvim_core::PAGE_BYTES;
use kvim_path::WorktreeConfinementError;
use kvim_settings::FileSettings;

use super::{FileIdentity, OpenError};
use crate::open::{OpenRefusal, open_regular};

/// The bytes of one regular file and the state that they were read in.
pub(super) type Content = (Vec<u8>, FileIdentity);

/// How far the read of one file is.
///
/// The worker of a load counts the bytes that it read. The owner of the
/// request keeps a copy and shows the percent while the load runs. Two values
/// are equal when they belong to one load.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use kvim_path::{WorktreeRelativePath, WorktreeRoot};
/// use kvim_settings::FileSettings;
/// use kvim_workspace::{LoadProgress, load_reporting};
///
/// let root = Arc::new(WorktreeRoot::open(env!("CARGO_MANIFEST_DIR"))?);
/// let path = WorktreeRelativePath::new("Cargo.toml")?;
/// let progress = LoadProgress::default();
/// assert_eq!(progress.percent(), None);
///
/// let loaded = load_reporting(&root, &path, &FileSettings::default(), &progress)?;
/// assert!(!loaded.text.is_empty());
/// assert_eq!(progress.percent(), Some(100));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Default)]
pub struct LoadProgress(Arc<LoadFacts>);

#[derive(Debug, Default)]
struct LoadFacts {
    read: AtomicU64,
    /// The size of the file plus one, or zero before the worker knows it.
    total: AtomicU64,
}

impl LoadProgress {
    /// Returns the read part of the file in percent.
    ///
    /// Returns `None` before the worker knows the size of the file.
    #[must_use]
    pub fn percent(&self) -> Option<u8> {
        let total = self.0.total.load(Ordering::Relaxed).checked_sub(1)?;
        let read = self.0.read.load(Ordering::Relaxed).min(total);
        let percent = read.saturating_mul(100).checked_div(total).unwrap_or(100);
        Some(u8::try_from(percent).unwrap_or(100))
    }

    /// Records the size of the file and the bytes that the worker read.
    #[doc(hidden)]
    pub fn record(&self, read: u64, total: u64) {
        self.0
            .total
            .store(total.saturating_add(1), Ordering::Relaxed);
        self.0.read.store(read, Ordering::Relaxed);
    }
}

/// Reads the bytes of one existing regular file, inside the size bound.
pub(super) fn read_content(
    directory: &cap_fs::Dir,
    path: &Path,
    files: &FileSettings,
    progress: &LoadProgress,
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
    let size = metadata.len();
    if size > files.large_file_bytes {
        return Err(OpenError::TooLarge {
            bytes: size,
            max_bytes: files.large_file_bytes,
        });
    }

    // The read stops one byte above the threshold, so a file that grows
    // between the metadata read and the content read never enters memory.
    let mut limited = Read::by_ref(&mut file).take(files.large_file_bytes.saturating_add(1));
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    let mut page = vec![0_u8; PAGE_BYTES];
    progress.record(0, size);
    loop {
        let read = match limited.read(&mut page) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(OpenError::Read(error)),
        };
        bytes.extend_from_slice(&page[..read]);
        progress.record(bytes.len() as u64, size);
    }
    if bytes.len() as u64 > files.large_file_bytes {
        return Err(OpenError::TooLarge {
            bytes: file
                .metadata()
                .map_err(OpenError::Read)?
                .len()
                .max(bytes.len() as u64),
            max_bytes: files.large_file_bytes,
        });
    }
    progress.record(size, size);
    let identity = FileIdentity::from_metadata(&metadata);
    let descriptor_identity =
        FileIdentity::from_metadata(&file.metadata().map_err(OpenError::Read)?);
    if descriptor_identity != identity {
        return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
    }
    Ok((bytes, identity))
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
