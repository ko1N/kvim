//! The page index of a large file, kept for the next open.
//!
//! The worker writes the complete index to the state directory, with mode
//! 0600. The next open reads it and runs no index pass. The size, the time,
//! and the file number of the file validate it, and so does the checksum of
//! the last page, which costs one page read. Every other state gives no index,
//! and the open runs the pass again. `docs/large-files.md` owns the rule.
//!
//! The size of the stored file follows from the size of the large file: 24
//! bytes for each page. The reader computes that size first, so it reads no
//! more than the index of the present file needs.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use kvim_core::{FileOffset, PAGE_BYTES, PageIndex, PageNumber, PageTotals};

use super::file::PagedFile;
use crate::file::FileIdentity;
use crate::hash::content_hash;
use crate::open::{create_private_directories, read_bounded, replace_private_file};

/// The version of the stored page index. A file of another version is ignored.
pub const PAGE_INDEX_VERSION: u32 = 1;

/// The directory of the stored indexes below the state directory.
const PAGE_INDEX_DIRECTORY: &str = "kvim/page-index";

const MAGIC: &[u8; 8] = b"KVIMPGIX";

/// The bytes in front of the page totals: the magic, the version, the page
/// size, the file size, the time flag with seconds and nanoseconds, the
/// device, the file number, the line-break flag, and the page count.
const HEADER_BYTES: usize = 8 + 4 + 4 + 8 + (1 + 8 + 4) + 8 + 8 + 1 + 8;

/// The bytes of the totals of one page, and of the hash at the end.
const ENTRY_BYTES: usize = 24;
const HASH_BYTES: usize = 8;

/// Returns the path of the stored index of one file.
///
/// `state` is the state directory that the caller injects, and `file` is the
/// absolute path of the large file.
#[must_use]
pub fn page_index_path(state: &Path, file: &Path) -> PathBuf {
    let name = format!(
        "{:016x}.pages",
        content_hash(file.as_os_str().as_encoded_bytes())
    );
    state.join(PAGE_INDEX_DIRECTORY).join(name)
}

fn header(identity: &FileIdentity, ends_with_line_break: bool, pages: u64) -> Vec<u8> {
    let modified = identity
        .modified
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
    let mut bytes = Vec::with_capacity(HEADER_BYTES);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&PAGE_INDEX_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(PAGE_BYTES as u32).to_le_bytes());
    bytes.extend_from_slice(&identity.len_bytes.to_le_bytes());
    bytes.push(u8::from(modified.is_some()));
    let modified = modified.unwrap_or(Duration::ZERO);
    bytes.extend_from_slice(&modified.as_secs().to_le_bytes());
    bytes.extend_from_slice(&modified.subsec_nanos().to_le_bytes());
    bytes.extend_from_slice(&identity.node.device.to_le_bytes());
    bytes.extend_from_slice(&identity.node.inode.to_le_bytes());
    bytes.push(u8::from(ends_with_line_break));
    bytes.extend_from_slice(&pages.to_le_bytes());
    debug_assert_eq!(bytes.len(), HEADER_BYTES);
    bytes
}

/// Writes the complete index of one file to the state directory.
///
/// `identity` is the identity of the file behind the last read of the index
/// pass. The file has mode 0600, and a rename publishes it. The call blocks.
/// Run it on a worker only.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidInput`] for an index that does not cover
/// the file of `identity`, and the failure of the write.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
///
/// use cap_std::ambient_authority;
/// use cap_std::fs::Dir;
/// use kvim_core::PageIndex;
/// use kvim_workspace::{PagedFile, page_index_path, read_page_index, write_page_index};
///
/// # fn index_of(_: &PagedFile) -> PageIndex { PageIndex::new() }
/// let directory = Dir::open_ambient_dir("/var/log", ambient_authority())?;
/// let (file, _) = PagedFile::open(&directory, Path::new("syslog"))?;
/// let stored = page_index_path(Path::new("/home/user/.local/state"), Path::new("/var/log/syslog"));
/// let index = match read_page_index(&stored, &file) {
///     Some(index) => index,
///     None => {
///         let index = index_of(&file);
///         write_page_index(&stored, &file.identity()?, &index)?;
///         index
///     }
/// };
/// # let _ = index;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn write_page_index(path: &Path, identity: &FileIdentity, index: &PageIndex) -> io::Result<()> {
    let complete = index.len_bytes().get() == identity.len_bytes
        && index.text_end() == index.len_bytes()
        && index.page_count() > 0;
    let Some(directory) = path.parent().filter(|_| complete) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut bytes = header(identity, index.ends_with_line_break(), index.page_count());
    bytes.reserve(index.page_count() as usize * ENTRY_BYTES + HASH_BYTES);
    for totals in index.iter() {
        bytes.extend_from_slice(&totals.line_breaks.to_le_bytes());
        bytes.extend_from_slice(&totals.chars.to_le_bytes());
        bytes.extend_from_slice(&totals.checksum.to_le_bytes());
    }
    let hash = content_hash(&bytes);
    bytes.extend_from_slice(&hash.to_le_bytes());
    create_private_directories(directory)?;
    replace_private_file(path, &bytes)
}

/// Reads the stored index of an open file.
///
/// Returns `None` for a missing, damaged, or older stored file, and for a
/// file that changed since the index was written. The open then runs the
/// index pass, so no failure here fails an open. A returned index needed no
/// page of the file except the last one, whose checksum the read compares.
/// The call blocks. Run it on a worker only.
#[must_use]
pub fn read_page_index(path: &Path, file: &PagedFile) -> Option<PageIndex> {
    let identity = file.identity().ok()?;
    let pages = identity.len_bytes.div_ceil(PAGE_BYTES as u64);
    let page_count = usize::try_from(pages).ok()?;
    let stored_len = page_count
        .checked_mul(ENTRY_BYTES)?
        .checked_add(HEADER_BYTES + HASH_BYTES)?;
    let bytes = read_bounded(path, stored_len as u64).ok()?;
    if bytes.len() != stored_len || page_count == 0 {
        return None;
    }
    let (body, hash) = bytes.split_at(stored_len - HASH_BYTES);
    if content_hash(body).to_le_bytes() != *hash {
        return None;
    }
    // The header holds the identity, so one comparison checks the magic, the
    // version, the page size, the page count, and the file.
    let (found, entries) = body.split_at(HEADER_BYTES);
    let ends_with_line_break = found[HEADER_BYTES - 9] == 1;
    if found != header(&identity, ends_with_line_break, pages) {
        return None;
    }
    let number = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().expect("eight bytes"));
    let totals: Vec<PageTotals> = entries
        .chunks_exact(ENTRY_BYTES)
        .map(|entry| PageTotals {
            line_breaks: number(&entry[..8]),
            chars: number(&entry[8..16]),
            checksum: number(&entry[16..]),
        })
        .collect();
    let checksum = totals.last()?.checksum;
    let len_bytes = FileOffset::new(identity.len_bytes);
    let index = PageIndex::from_totals(totals, len_bytes, ends_with_line_break).ok()?;
    let last = PageNumber::new(pages - 1);
    file.read_page(last, index.page_len(last), checksum).ok()?;
    // The file can change between the two reads of its identity.
    (file.identity().ok()? == identity).then_some(index)
}
