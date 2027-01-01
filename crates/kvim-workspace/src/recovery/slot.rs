//! The record names of one file, their lock files, and their life cycle.
//!
//! One file has [`RECOVERY_NAMES_MAX`] record names (D-018): `<hash>.kvr`, then
//! `<hash>.1.kvr` to `<hash>.587.kvr`. Each editor session takes one free name
//! for each file that it holds, and it writes and deletes only that record. A
//! valid record at another name is undecided: only an explicit decision of the
//! user restores or discards it.
//!
//! # Lock protocol
//!
//! A lock file beside each record (`<hash>.lock`, `<hash>.N.lock`) marks the
//! name of a running editor (D-019).
//!
//! 1. A process opens or creates the lock file. It takes an exclusive lock and
//!    does not wait.
//! 2. It then checks that the path still names the file that it locked. If not,
//!    the name counts as busy.
//! 3. Only the holder of a lock removes its lock file, and it removes the file
//!    before it releases the lock.
//!
//! A process can lock a file that another holder removed a moment before. Step
//! 2 rejects that file. A process that passes step 2 holds the only lock that
//! another process can find at the path, because no other process may remove
//! the file (step 3). No step waits or repeats, so the protocol needs no retry
//! count. A crash releases the lock and leaves the file, and the next claim of
//! the name takes and removes it.
//!
//! The standard library opens each file with close-on-exec, and the release
//! unlocks explicitly, so a child process does not keep a lock. A process-wide
//! set of held paths keeps two editors of one process apart also on a file
//! system that gives locks to a process and not to an open file.
//!
//! A file system without locks protects no name. Each record is then a crash
//! record. A session replaces a record only while the record holds the bytes
//! that this session wrote there or adopted for a restore. It deletes only a
//! record that it wrote.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io;
use std::iter;
use std::mem;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use thiserror::Error;

use kvim_core::TextBuffer;

use super::large;
use super::log::{self, LoggedChange};
use super::{
    RECOVERY_DIRECTORY, RECOVERY_RECORD_EXTENSION, RecoveryBaseline, RecoveryError, RecoveryRecord,
    RecoveryText, delete_recovery_record, write_recovery_bytes, write_recovery_record,
};
use crate::durable::{DurableOutcome, FailurePoint, Indeterminate, fail_at};
use crate::hash::{ContentHasher, content_hash};
use crate::open::{
    PRIVATE_FILE_MODE, close_state_directory, create_private_directories, open_regular_ambient,
    read_bounded,
};

/// The largest number of recovery records that one file holds.
///
/// The value is 588, the number of swap names that Neovim tries for one file
/// (D-018). Ordinary use needs 1 to 3. The name index is a `u16`.
pub const RECOVERY_NAMES_MAX: u16 = 588;

/// The extension of the lock file beside one record.
const RECOVERY_LOCK_EXTENSION: &str = "lock";

/// The lock paths that this process holds. The flag of one path reports that
/// its holder is closing, so the path is not another editor's.
static HELD: Mutex<BTreeMap<PathBuf, Arc<AtomicBool>>> = Mutex::new(BTreeMap::new());

fn held() -> MutexGuard<'static, BTreeMap<PathBuf, Arc<AtomicBool>>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The record path of one name under an injected state directory.
pub(super) fn record_name(state: &Path, target: &Path, index: u16) -> PathBuf {
    debug_assert!(
        index < RECOVERY_NAMES_MAX,
        "a name index comes from the loop"
    );
    let hash = content_hash(target.as_os_str().as_encoded_bytes());
    let name = if index == 0 {
        format!("{hash:016x}.{RECOVERY_RECORD_EXTENSION}")
    } else {
        format!("{hash:016x}.{index}.{RECOVERY_RECORD_EXTENSION}")
    };
    state.join(RECOVERY_DIRECTORY).join(name)
}

/// The names of one file that exist on disk, found by one directory listing.
///
/// A scan of all [`RECOVERY_NAMES_MAX`] names would otherwise probe each record
/// and each lock file by itself.
#[derive(Debug, Default)]
struct PresentNames {
    records: BTreeSet<u16>,
    locks: BTreeSet<u16>,
}

impl PresentNames {
    /// Lists the recovery directory once and keeps the names of `target`.
    fn of(state: &Path, target: &Path) -> io::Result<Self> {
        let hash = content_hash(target.as_os_str().as_encoded_bytes());
        let prefix = format!("{hash:016x}");
        let mut present = Self::default();
        let entries = match fs::read_dir(state.join(RECOVERY_DIRECTORY)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(present),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let name = entry?.file_name();
            let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
                continue;
            };
            let Some(rest) = rest.strip_prefix('.') else {
                continue;
            };
            // `kvr` and `lock` hold the name 0, and `N.kvr` and `N.lock` hold N.
            let (index, extension) = match rest.split_once('.') {
                None => (0, rest),
                Some((number, extension)) => {
                    let Ok(index) = number.parse::<u16>() else {
                        continue;
                    };
                    (index, extension)
                }
            };
            if index >= RECOVERY_NAMES_MAX {
                continue;
            }
            if extension == RECOVERY_RECORD_EXTENSION {
                present.records.insert(index);
            } else if extension == RECOVERY_LOCK_EXTENSION {
                present.locks.insert(index);
            }
        }
        Ok(present)
    }
}

/// The held lock of one name. The drop releases it.
#[derive(Debug)]
struct NameLock {
    path: PathBuf,
    /// The locked file, or `None` on a file system without locks.
    file: Option<File>,
}

impl Drop for NameLock {
    fn drop(&mut self) {
        let mut held = held();
        // The removal comes before the unlock (step 3). A file that stays costs
        // only its directory entry, and the next claim removes it.
        let _ = fs::remove_file(&self.path);
        if let Some(file) = &self.file {
            // The close that follows also releases the lock.
            let _ = file.unlock();
        }
        held.remove(&self.path);
    }
}

/// What one attempt to lock a name found.
enum Attempt {
    Taken(NameLock),
    /// Another living editor holds the name.
    Busy,
    /// An editor of this process holds the name and is closing it.
    Closing,
}

fn lock_name(path: PathBuf, closing: &Arc<AtomicBool>) -> io::Result<Attempt> {
    let mut held = held();
    if let Some(holder) = held.get(&path) {
        return Ok(if holder.load(Ordering::Acquire) {
            Attempt::Closing
        } else {
            Attempt::Busy
        });
    }
    if let Some(directory) = path.parent() {
        create_private_directories(directory)?;
    }
    let mut options = File::options();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(PRIVATE_FILE_MODE);
    let (file, _) = open_regular_ambient(&path, &mut options)?;
    // The mode above applies to a new lock file alone, and the umask narrows
    // it. A file system without file modes keeps its own.
    let _ = file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE));
    let locked = match fail_at(FailurePoint::RecoveryLock)
        .map_err(TryLockError::Error)
        .and_then(|()| file.try_lock())
    {
        Ok(()) if !is_at(&file, &path) => return Ok(Attempt::Busy),
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => return Ok(Attempt::Busy),
        Err(TryLockError::Error(_)) => None,
    };
    held.insert(path.clone(), Arc::clone(closing));
    Ok(Attempt::Taken(NameLock { path, file: locked }))
}

/// Reports whether `path` still names the open `file` (step 2).
#[cfg(unix)]
fn is_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    match (file.metadata(), fs::metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_at(_file: &File, path: &Path) -> bool {
    path.exists()
}

/// The state of one record name that this session does not hold.
///
/// The name that the session holds is [`Own::Name`].
enum NameState {
    /// No valid record and no holder. A damaged record counts as absent.
    Free(NameLock),
    /// A valid record that no living editor holds, with its write time and
    /// its byte hash.
    Undecided(NameLock, Box<RecoveryRecord>, SystemTime, u64),
    /// Another living editor holds the name.
    Foreign,
    /// The name is not usable, and no other editor is the reason: an editor of
    /// this process is closing it, or the record cannot be read.
    Unusable,
}

fn inspect(
    state: &Path,
    target: &Path,
    index: u16,
    closing: &Arc<AtomicBool>,
) -> io::Result<NameState> {
    let path = record_name(state, target, index);
    let lock = match lock_name(path.with_extension(RECOVERY_LOCK_EXTENSION), closing)? {
        Attempt::Taken(lock) => lock,
        Attempt::Busy => return Ok(NameState::Foreign),
        Attempt::Closing => return Ok(NameState::Unusable),
    };
    Ok(match read_name(&path, target) {
        Ok(Some((record, written, hash))) => {
            NameState::Undecided(lock, Box::new(record), written, hash)
        }
        Ok(None) => NameState::Free(lock),
        Err(_) => NameState::Unusable,
    })
}

/// Reads the valid record at one name, with its write time and its byte hash.
///
/// A record has no size bound of its own: its log holds the changes since the
/// last save.
fn read_name(path: &Path, target: &Path) -> io::Result<Option<(RecoveryRecord, SystemTime, u64)>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let bytes = read_bounded(path, u64::MAX)?;
    let written = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    Ok(RecoveryRecord::decode_of(&bytes, target)
        .map(|(record, _)| (record, written, content_hash(&bytes))))
}

/// What one session knows about the record at its name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Content {
    /// The session neither wrote nor adopted a record there.
    Nothing,
    /// A restore adopted the record with these bytes. The session has not
    /// written there, so it must not delete the record.
    Adopted(u64),
    /// The session wrote the record with these bytes.
    Written(u64),
}

/// The record that this session wrote, so the next checkpoint appends only
/// its change.
#[derive(Debug)]
struct Logged {
    baseline: RecoveryBaseline,
    /// The text that the record replays to.
    text: TextBuffer,
    /// The bytes of the record up to its last complete entry.
    valid_bytes: u64,
    /// The hash of those bytes.
    hash: ContentHasher,
}

/// The name that one session holds.
#[derive(Debug)]
struct OwnName {
    lock: NameLock,
    record: PathBuf,
    content: Content,
    /// The record of this session, while [`Content::Written`] holds.
    logged: Option<Box<Logged>>,
}

impl OwnName {
    fn new(lock: NameLock) -> Self {
        let record = lock.path.with_extension(RECOVERY_RECORD_EXTENSION);
        Self {
            lock,
            record,
            content: Content::Nothing,
            logged: None,
        }
    }

    /// Reports whether another process replaced the record. Only a file system
    /// without locks permits that.
    fn was_replaced(&self, target: &Path) -> bool {
        if self.lock.file.is_some() {
            return false;
        }
        match read_name(&self.record, target) {
            Ok(Some((_, _, hash))) => match self.content {
                Content::Nothing => true,
                Content::Adopted(known) | Content::Written(known) => known != hash,
            },
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Appends the change of one checkpoint to the record of this session. A
    /// record of another baseline, or no record, gets a complete new record.
    fn write(&mut self, text: &RecoveryText) -> DurableOutcome<(), RecoveryError> {
        if let Some(base) = &text.base {
            return self.write_large(text, base);
        }
        let Ok(content) = text.content() else {
            return DurableOutcome::Unchanged(RecoveryError::NotResident);
        };
        if matches!(self.content, Content::Written(_))
            && let Some(logged) = self
                .logged
                .as_mut()
                .filter(|logged| logged.baseline == *text.baseline())
        {
            let Ok(old) = logged.text.file_content() else {
                return DurableOutcome::Unchanged(RecoveryError::NotResident);
            };
            let Some(change) = LoggedChange::between(&old, &content, text.revision()) else {
                logged.text = text.text.snapshot();
                return DurableOutcome::Committed(());
            };
            let entry = change.encode();
            return match log::append(&self.record, logged.valid_bytes, &entry) {
                Ok(()) => {
                    logged.valid_bytes += entry.len() as u64;
                    logged.hash.update(&entry);
                    logged.text = text.text.snapshot();
                    self.content = Content::Written(logged.hash.finish());
                    DurableOutcome::Committed(())
                }
                // The next append cuts a torn entry away first.
                Err(source) => DurableOutcome::Indeterminate(Indeterminate::from_operation(
                    RecoveryError::Write(source),
                    Vec::new(),
                    vec![self.record.clone()],
                )),
            };
        }
        let bytes = text.record(content).encode();
        self.write_whole(text, &bytes)
    }

    /// Appends the change of one checkpoint of a large file. The first
    /// checkpoint writes the header and the change since the baseline text.
    fn write_large(
        &mut self,
        text: &RecoveryText,
        base: &TextBuffer,
    ) -> DurableOutcome<(), RecoveryError> {
        let logged = self
            .logged
            .as_mut()
            .filter(|logged| {
                matches!(self.content, Content::Written(_)) && logged.baseline == *text.baseline()
            });
        let older = logged.as_ref().map_or(base, |logged| &logged.text);
        let Ok(change) = large::change_between(older, &text.text) else {
            return DurableOutcome::Unchanged(RecoveryError::NotResident);
        };
        if let Some(logged) = logged {
            let Some(change) = change else {
                logged.text = text.text.snapshot();
                return DurableOutcome::Committed(());
            };
            let entry = change.logged().encode();
            return match log::append(&self.record, logged.valid_bytes, &entry) {
                Ok(()) => {
                    logged.valid_bytes += entry.len() as u64;
                    logged.hash.update(&entry);
                    logged.text = text.text.snapshot();
                    self.content = Content::Written(logged.hash.finish());
                    DurableOutcome::Committed(())
                }
                Err(source) => DurableOutcome::Indeterminate(Indeterminate::from_operation(
                    RecoveryError::Write(source),
                    Vec::new(),
                    vec![self.record.clone()],
                )),
            };
        }
        let mut record = text.record(String::new());
        record.changes.extend(change);
        self.write_whole(text, &record.encode())
    }

    /// Replaces the record with complete bytes, and keeps the text that they
    /// replay to for the next append.
    fn write_whole(
        &mut self,
        text: &RecoveryText,
        bytes: &[u8],
    ) -> DurableOutcome<(), RecoveryError> {
        let outcome = write_recovery_bytes(&self.record, bytes);
        if !matches!(outcome, DurableOutcome::Unchanged(_)) {
            let mut hash = ContentHasher::new();
            hash.update(bytes);
            self.content = Content::Written(hash.finish());
            self.logged = matches!(outcome, DurableOutcome::Committed(())).then(|| {
                Box::new(Logged {
                    baseline: text.baseline().clone(),
                    text: text.text.snapshot(),
                    valid_bytes: bytes.len() as u64,
                    hash,
                })
            });
        }
        outcome
    }

    fn delete(&mut self) -> DurableOutcome<(), RecoveryError> {
        match self.content {
            Content::Nothing | Content::Adopted(_) => return DurableOutcome::Committed(()),
            Content::Written(_) => {}
        }
        let outcome = delete_recovery_record(&self.record);
        if matches!(outcome, DurableOutcome::Committed(())) {
            self.content = Content::Nothing;
            self.logged = None;
        }
        outcome
    }
}

/// The name of one session for one file.
#[derive(Debug)]
enum Own {
    /// The session holds no name and has not looked for one.
    Unclaimed,
    Name(OwnName),
    /// Each name held a record or another editor. Edits have no protection.
    Exhausted,
}

/// Takes the first free name of one target.
fn take_free(
    state: &Path,
    target: &Path,
    closing: &Arc<AtomicBool>,
) -> io::Result<Option<OwnName>> {
    for index in 0..RECOVERY_NAMES_MAX {
        if let NameState::Free(lock) = inspect(state, target, index, closing)? {
            return Ok(Some(OwnName::new(lock)));
        }
    }
    Ok(None)
}

/// A valid record that waits for a decision of the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndecidedRecord {
    index: u16,
    record: RecoveryRecord,
    written: SystemTime,
}

impl UndecidedRecord {
    /// Returns the record.
    #[must_use]
    pub const fn record(&self) -> &RecoveryRecord {
        &self.record
    }
}

/// What the claim of one file found.
#[derive(Debug, Default)]
pub struct RecoveryScan {
    /// The unheld records, newest first. The format holds no time, so the
    /// order comes from the file time of the last write. Each checkpoint
    /// replaces its file, and a rename keeps the time.
    pub undecided: Vec<UndecidedRecord>,
    /// Another living editor holds a name of this file.
    pub open_elsewhere: bool,
    /// Each name is in use, so the session holds none.
    pub protection: Protection,
}

/// Whether the edits of a session have a record name.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Protection {
    /// The session holds a name, or has not needed one.
    #[default]
    Protected,
    /// Each name is in use.
    Unprotected,
}

/// Why a decision on an undecided record changed nothing.
#[derive(Debug, Error)]
pub enum RecoveryRefusal {
    /// A living editor holds the record.
    #[error("the recovery record belongs to a running kvim process")]
    Held,
    /// The record that the session listed is not there.
    #[error("the recovery record no longer exists")]
    Gone,
    /// A file operation failed.
    #[error("the recovery record could not be changed")]
    Failed(#[source] RecoveryError),
}

#[derive(Debug)]
struct Owned {
    target: PathBuf,
    own: Own,
    /// The name that a restore replaced. Its record stays until the restored
    /// record holds the text of this session.
    replaced: Option<OwnName>,
}

#[derive(Debug)]
struct Shared {
    state: PathBuf,
    closing: Arc<AtomicBool>,
    owned: Mutex<Owned>,
}

/// The recovery record of one session for one file.
///
/// Each method except [`Self::new`] and [`Self::close_soon`] blocks on file
/// work. Run it on a worker only. The drop of the last clone releases a name
/// that [`Self::release`] did not release.
#[derive(Clone, Debug)]
pub struct RecoveryHandle(Arc<Shared>);

impl RecoveryHandle {
    /// Creates a handle that holds no name yet. It touches no file.
    #[must_use]
    pub fn new(state: PathBuf, target: PathBuf) -> Self {
        Self(Arc::new(Shared {
            state,
            closing: Arc::new(AtomicBool::new(false)),
            owned: Mutex::new(Owned {
                target,
                own: Own::Unclaimed,
                replaced: None,
            }),
        }))
    }

    fn owned(&self) -> MutexGuard<'_, Owned> {
        self.0.owned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a free name and lists the undecided records.
    ///
    /// A repeated call lists the records again. It keeps the held name and does not report its
    /// own lock as another editor.
    ///
    /// # Errors
    ///
    /// Returns the error of a lock file that could not be opened.
    pub fn claim(&self) -> io::Result<RecoveryScan> {
        let shared = &*self.0;
        close_state_directory(&shared.state);
        let mut owned = self.owned();
        let mut own = None;
        let mut scan = RecoveryScan::default();
        let held: Vec<&Path> = match &owned.own {
            Own::Name(name) => iter::once(name)
                .chain(owned.replaced.as_ref())
                .map(|name| name.record.as_path())
                .collect(),
            Own::Unclaimed | Own::Exhausted => Vec::new(),
        };
        let holds_name = !held.is_empty();
        let present = PresentNames::of(&shared.state, &owned.target)?;
        for index in 0..RECOVERY_NAMES_MAX {
            let path = record_name(&shared.state, &owned.target, index);
            if held.contains(&path.as_path()) {
                continue;
            }
            // An absent name needs no lock file once the session holds a name.
            if (holds_name || own.is_some())
                && !present.records.contains(&index)
                && !present.locks.contains(&index)
            {
                continue;
            }
            match inspect(&shared.state, &owned.target, index, &shared.closing)? {
                NameState::Free(lock) => {
                    // A second free lock drops here and removes its stale file.
                    own.get_or_insert_with(|| OwnName::new(lock));
                }
                NameState::Undecided(_, record, written, _) => {
                    scan.undecided.push(UndecidedRecord {
                        index,
                        record: *record,
                        written,
                    });
                }
                NameState::Foreign => scan.open_elsewhere = true,
                NameState::Unusable => {}
            }
        }
        scan.undecided.sort_by_key(|entry| Reverse(entry.written));
        if !holds_name {
            if own.is_none() {
                scan.protection = Protection::Unprotected;
            }
            owned.own = own.map_or(Own::Exhausted, Own::Name);
        }
        Ok(scan)
    }

    /// Returns the held name, and takes one for an unclaimed session.
    fn name<'a>(&self, owned: &'a mut Owned) -> io::Result<Option<&'a mut OwnName>> {
        let replaced = matches!(&owned.own, Own::Name(name) if name.was_replaced(&owned.target));
        if replaced || matches!(owned.own, Own::Unclaimed) {
            close_state_directory(&self.0.state);
            owned.own = take_free(&self.0.state, &owned.target, &self.0.closing)?
                .map_or(Own::Exhausted, Own::Name);
        }
        Ok(match &mut owned.own {
            Own::Name(name) => Some(name),
            Own::Unclaimed | Own::Exhausted => None,
        })
    }

    /// Writes the checkpoint of this session: its change, or a complete
    /// record when the session holds none of this baseline yet.
    pub fn write(&self, record: &RecoveryText) -> DurableOutcome<Protection, RecoveryError> {
        let mut owned = self.owned();
        debug_assert_eq!(
            record.target(),
            owned.target,
            "the caller retargets the handle before it writes"
        );
        let name = match self.name(&mut owned) {
            Ok(Some(name)) => name,
            Ok(None) => return DurableOutcome::Committed(Protection::Unprotected),
            Err(source) => return DurableOutcome::Unchanged(RecoveryError::Lock(source)),
        };
        match name.write(record) {
            DurableOutcome::Committed(()) => {}
            DurableOutcome::Unchanged(error) => return DurableOutcome::Unchanged(error),
            DurableOutcome::Indeterminate(report) => return DurableOutcome::Indeterminate(report),
        }
        match owned.replaced.take().map(|mut name| name.delete()) {
            None | Some(DurableOutcome::Committed(())) => {
                DurableOutcome::Committed(Protection::Protected)
            }
            Some(DurableOutcome::Unchanged(error)) => DurableOutcome::Unchanged(error),
            Some(DurableOutcome::Indeterminate(report)) => DurableOutcome::Indeterminate(report),
        }
    }

    /// Deletes the records that this session wrote.
    pub fn delete(&self) -> DurableOutcome<(), RecoveryError> {
        let mut owned = self.owned();
        let target = owned.target.clone();
        if let Some(mut name) = owned.replaced.take() {
            match name.delete() {
                DurableOutcome::Committed(()) => {}
                failed => return failed,
            }
        }
        match &mut owned.own {
            Own::Name(name) if !name.was_replaced(&target) => name.delete(),
            Own::Name(_) | Own::Unclaimed | Own::Exhausted => DurableOutcome::Committed(()),
        }
    }

    /// Takes a name under `target` and moves the record of this session there.
    ///
    /// The new record is durable before the old one goes. Without a free name,
    /// the old record stays where it is.
    pub fn retarget(&self, target: &Path) -> DurableOutcome<Protection, RecoveryError> {
        let mut owned = self.owned();
        if owned.target == target {
            return DurableOutcome::Committed(Protection::Protected);
        }
        let mut new = match take_free(&self.0.state, target, &self.0.closing) {
            Ok(new) => new,
            Err(source) => return DurableOutcome::Unchanged(RecoveryError::Lock(source)),
        };
        if let (Own::Name(old), Some(new)) = (&mut owned.own, &mut new)
            && old.content != Content::Nothing
        {
            let adopted = matches!(old.content, Content::Adopted(_));
            match move_record(&old.record, &new.record, target) {
                DurableOutcome::Committed(hash) => {
                    new.content = hash.map_or(Content::Nothing, |hash| {
                        if adopted {
                            Content::Adopted(hash)
                        } else {
                            Content::Written(hash)
                        }
                    });
                }
                DurableOutcome::Unchanged(error) => return DurableOutcome::Unchanged(error),
                DurableOutcome::Indeterminate(report) => {
                    return DurableOutcome::Indeterminate(report);
                }
            }
        }
        owned.target = target.to_path_buf();
        let protection = if new.is_some() {
            Protection::Protected
        } else {
            Protection::Unprotected
        };
        owned.own = new.map_or(Own::Exhausted, Own::Name);
        DurableOutcome::Committed(protection)
    }

    /// Locks one listed record, when it is still the listed one.
    fn lock_listed(
        &self,
        target: &Path,
        listed: &UndecidedRecord,
    ) -> Result<(NameLock, u64), RecoveryRefusal> {
        match inspect(&self.0.state, target, listed.index, &self.0.closing) {
            Ok(NameState::Undecided(lock, record, _, hash)) if *record == listed.record => {
                Ok((lock, hash))
            }
            Ok(NameState::Foreign) => Err(RecoveryRefusal::Held),
            Ok(NameState::Free(_) | NameState::Undecided(..) | NameState::Unusable) => {
                Err(RecoveryRefusal::Gone)
            }
            Err(source) => Err(RecoveryRefusal::Failed(RecoveryError::Lock(source))),
        }
    }

    /// Makes one listed record the record of this session, for a restore.
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryRefusal`] when a living editor holds the record, or
    /// when the record is gone.
    pub fn adopt(&self, listed: &UndecidedRecord) -> Result<(), RecoveryRefusal> {
        let mut owned = self.owned();
        let (lock, hash) = self.lock_listed(&owned.target, listed)?;
        let mut adopted = OwnName::new(lock);
        adopted.content = Content::Adopted(hash);
        let previous = mem::replace(&mut owned.own, Own::Name(adopted));
        if let Own::Name(previous) = previous
            && matches!(previous.content, Content::Written(_))
        {
            owned.replaced = Some(previous);
        }
        Ok(())
    }

    /// Deletes one listed record.
    ///
    /// # Errors
    ///
    /// Returns [`RecoveryRefusal`] when a living editor holds the record, the
    /// record is gone, or the deletion failed.
    pub fn discard(&self, listed: &UndecidedRecord) -> Result<(), RecoveryRefusal> {
        let mut owned = self.owned();
        let (lock, _) = self.lock_listed(&owned.target, listed)?;
        let path = lock.path.with_extension(RECOVERY_RECORD_EXTENSION);
        match delete_recovery_record(&path) {
            DurableOutcome::Committed(()) => {}
            DurableOutcome::Unchanged(error) => return Err(RecoveryRefusal::Failed(error)),
            DurableOutcome::Indeterminate(report) => {
                return Err(RecoveryRefusal::Failed(report.into_primary()));
            }
        }
        drop(lock);
        // A name is free now. A session without one takes it at its next write.
        if matches!(owned.own, Own::Exhausted) {
            owned.own = Own::Unclaimed;
        }
        Ok(())
    }

    /// Reports that this session is about to release its name, so that a new
    /// open in this process does not report another editor. It touches no file.
    pub fn close_soon(&self) {
        self.0.closing.store(true, Ordering::Release);
    }

    /// Releases the held name. The records stay.
    pub fn release(&self) {
        let mut owned = self.owned();
        owned.replaced = None;
        owned.own = Own::Unclaimed;
    }

    /// Moves the undecided records of a renamed file to its new path.
    ///
    /// The result pairs each listed record that moved with its new listing. A
    /// held record stays. A record also stays when the new path has no free
    /// name, or when a file operation fails.
    #[must_use]
    pub fn move_undecided(
        &self,
        from: &Path,
        to: &Path,
    ) -> (Vec<(UndecidedRecord, UndecidedRecord)>, Vec<RecoveryError>) {
        let (state, closing) = (&self.0.state, &self.0.closing);
        let mut moved = Vec::new();
        let mut failures = Vec::new();
        let present = match PresentNames::of(state, from) {
            Ok(present) => present,
            Err(source) => {
                failures.push(RecoveryError::Lock(source));
                return (moved, failures);
            }
        };
        for index in 0..RECOVERY_NAMES_MAX {
            if !present.records.contains(&index) {
                continue;
            }
            let Ok(NameState::Undecided(lock, record, written, _)) =
                inspect(state, from, index, closing)
            else {
                continue;
            };
            let new = match take_free(state, to, closing) {
                Ok(Some(new)) => new,
                Ok(None) => break,
                Err(source) => {
                    failures.push(RecoveryError::Lock(source));
                    break;
                }
            };
            let old_path = lock.path.with_extension(RECOVERY_RECORD_EXTENSION);
            match move_record(&old_path, &new.record, to) {
                DurableOutcome::Committed(_) => {
                    let mut retargeted = (*record).clone();
                    retargeted.target = to.to_path_buf();
                    let new_index = (0..RECOVERY_NAMES_MAX)
                        .find(|index| record_name(state, to, *index) == new.record)
                        .expect("the free name is one of the names of the target");
                    moved.push((
                        UndecidedRecord {
                            index,
                            record: *record,
                            written,
                        },
                        UndecidedRecord {
                            index: new_index,
                            record: retargeted,
                            written,
                        },
                    ));
                }
                DurableOutcome::Unchanged(error) => failures.push(error),
                DurableOutcome::Indeterminate(report) => failures.push(report.into_primary()),
            }
        }
        (moved, failures)
    }
}

/// Writes the record at `from` for `target` to `to`, keeps its time, and only
/// then deletes `from`. Returns the byte hash of the new record.
fn move_record(
    from: &Path,
    to: &Path,
    target: &Path,
) -> DurableOutcome<Option<u64>, RecoveryError> {
    let read = fs::metadata(from)
        .and_then(|metadata| metadata.modified())
        .and_then(|written| read_bounded(from, u64::MAX).map(|bytes| (bytes, written)));
    let (bytes, written) = match read {
        Ok(read) => read,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return DurableOutcome::Committed(None);
        }
        Err(source) => return DurableOutcome::Unchanged(RecoveryError::Write(source)),
    };
    let Some(record) = RecoveryRecord::decode_for_move(&bytes, target) else {
        return DurableOutcome::Committed(None);
    };
    match write_recovery_record(to, &record) {
        DurableOutcome::Committed(()) => {}
        DurableOutcome::Unchanged(error) => return DurableOutcome::Unchanged(error),
        DurableOutcome::Indeterminate(report) => return DurableOutcome::Indeterminate(report),
    }
    // The order of the records comes from this time. A file system that
    // refuses it only changes the order of the list.
    let _ = open_regular_ambient(to, File::options().write(true))
        .map_err(io::Error::from)
        .and_then(|(file, _)| file.set_modified(written));
    match delete_recovery_record(from) {
        DurableOutcome::Committed(()) => {
            DurableOutcome::Committed(Some(content_hash(&record.encode())))
        }
        DurableOutcome::Unchanged(error) => DurableOutcome::Unchanged(error),
        DurableOutcome::Indeterminate(report) => DurableOutcome::Indeterminate(report),
    }
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;
