//! The file operations that the editor hands to the bounded worker service.
//!
//! One [`FileRequest`] holds every value that the operation needs, so the
//! worker never reads editor state. One [`FileResult`] holds the complete
//! candidate, so the event loop applies it as one transition. See
//! `docs/responsiveness.md`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvim_core::{BufferBytesMax, BufferRevision, LoadError, TextBuffer};
use kvim_path::{WorktreeConfinementError, WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;

use crate::durable::DurableOutcome;

use super::buffer::{BUFFERS_MAX, BufferId};
use super::file::{self, FileChange, FileIdentity, FileTarget, OpenError, SaveError};
use super::recovery::{RecoveryHandle, RecoveryScan};
use super::undo_file::{self, UndoRecord};
use crate::file::{SaveIntent, WriteNotice};
use crate::open::close_state_directory;

/// One file to load into a new buffer.
#[derive(Clone, Debug)]
pub struct OpenRequest {
    /// The capability root that owns the file access.
    pub root: Arc<WorktreeRoot>,
    /// The validated path that the user named.
    pub path: WorktreeRelativePath,
    /// The load and save policy of this editor.
    pub files: FileSettings,
    /// The state directory that the caller injects. It holds the persistent
    /// undo files and the crash-recovery records. Without it, the open reads
    /// neither.
    pub state_directory: Option<PathBuf>,
    /// Whether the open takes a recovery record name.
    pub recovery: RecoveryLookup,
}

/// Whether one load takes part in crash recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryLookup {
    /// The open of a file that the session can edit: take a record name and
    /// list the undecided records.
    Claim,
    /// A view-only open, or a reload of a live buffer, which already holds its
    /// name. It takes no lock and writes nothing.
    Skip,
}

/// One buffer to write over its file.
#[derive(Debug)]
pub struct SaveRequest {
    /// The buffer that the result belongs to.
    pub buffer: BufferId,
    /// The validated canonical target that the save replaces.
    pub target: FileTarget,
    /// The complete buffer text with the line ending of the buffer.
    pub content: String,
    /// The buffer revision that produced the saved content.
    pub revision: BufferRevision,
    /// The file state that kvim observed at load time or after the last save.
    pub expected: Option<FileIdentity>,
    /// Which refusals the save passes over.
    pub intent: SaveIntent,
    /// The buffer copy that produces the persistent undo file.
    pub snapshot: TextBuffer,
    /// The load and save policy of this editor.
    pub files: FileSettings,
    /// The state directory that the caller injects. Without it, the save writes
    /// no persistent undo file.
    pub state_directory: Option<PathBuf>,
    /// Receives the backup copy of a write in place, and the end of the write.
    pub notice: WriteNotice,
}

/// One buffer to write to a path that the user named, as `:w <path>` does.
///
/// The worker resolves the path, because the event loop reads no filesystem.
#[derive(Debug)]
pub struct SaveAsRequest {
    /// The buffer that the result belongs to.
    pub buffer: BufferId,
    /// The root of the named path.
    pub root: Arc<WorktreeRoot>,
    /// The validated path that the user named.
    pub path: WorktreeRelativePath,
    /// The target and the recorded file state of the buffer, or `None` for a
    /// buffer without a file. A save to the own target is a plain save.
    pub own: Option<(FileTarget, Option<FileIdentity>)>,
    /// The targets of every other loaded buffer. No save writes one of them.
    pub others: Vec<FileTarget>,
    /// The complete buffer text with the line ending of the buffer.
    pub content: String,
    /// The buffer revision that produced the saved content.
    pub revision: BufferRevision,
    /// Which refusals the save passes over. [`SaveIntent::Force`] also
    /// replaces a file that exists.
    pub intent: SaveIntent,
    /// The buffer copy that produces the persistent undo file.
    pub snapshot: TextBuffer,
    /// The load and save policy of this editor.
    pub files: FileSettings,
    /// The state directory that the caller injects.
    pub state_directory: Option<PathBuf>,
    /// Whether the caller formats before a save of the own file or before a
    /// save that names the buffer. A copy never formats.
    pub format_first: bool,
    /// Receives the backup copy of a write in place, and the end of the write.
    pub notice: WriteNotice,
}

/// The largest number of buffers that one reload request checks.
///
/// One request checks every loaded buffer, so the buffer list is the bound.
pub const RELOAD_TARGETS_MAX: usize = BUFFERS_MAX;

/// What one reload target asks the worker to do with its file.
///
/// The event loop owns the unsaved state of a buffer, so it selects the trigger
/// before the request leaves. A buffer with unsaved changes can therefore never
/// reach the reading variants at all. See `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReloadTrigger {
    /// Read the file only when it differs from this recorded identity.
    ///
    /// The buffer holds no unsaved change, so the new text may replace it.
    Refresh(Option<FileIdentity>),
    /// Compare the file with this recorded identity and read no content.
    ///
    /// The buffer holds unsaved changes, which no reload may replace, so the
    /// editor reports the external change instead.
    Compare(Option<FileIdentity>),
    /// Read the file whatever its identity holds, because the user asked.
    Read,
}

/// One buffer that a reload request checks against its file.
#[derive(Clone, Debug)]
pub struct ReloadTarget {
    /// The buffer that the outcome belongs to.
    pub buffer: BufferId,
    /// The validated canonical target that the buffer holds.
    pub target: FileTarget,
    /// The persistent byte limit of the live buffer being replaced.
    pub bytes_max: BufferBytesMax,
    /// What the worker does with the file.
    pub trigger: ReloadTrigger,
}

/// The buffers to check against their files.
#[derive(Debug)]
pub struct ReloadRequest {
    /// The buffers to check, bounded by [`RELOAD_TARGETS_MAX`].
    pub targets: Vec<ReloadTarget>,
    /// The load and save policy of this editor.
    pub files: FileSettings,
    /// The state directory that the caller injects. Without it, a reloaded
    /// buffer has no persistent undo history.
    pub state_directory: Option<PathBuf>,
}

/// One blocking file operation.
#[derive(Debug)]
pub enum FileRequest {
    /// Load one file into a new buffer.
    Open(OpenRequest),
    /// Write one buffer over its file.
    Save(SaveRequest),
    /// Write one buffer to a named path. The result is [`FileResult::Saved`].
    SaveAs(SaveAsRequest),
    /// Check loaded buffers against their files and read the changed ones.
    Reload(ReloadRequest),
}

/// One buffer that the worker loaded.
#[derive(Debug)]
pub struct OpenedFile {
    /// The validated root and canonical contained target.
    pub target: FileTarget,
    /// The loaded text with its restored undo history.
    pub text: TextBuffer,
    /// The observed file state, or `None` while the path holds no file yet.
    pub identity: Option<FileIdentity>,
    /// The recovery name and the undecided records of the file.
    pub recovery: Option<Box<OpenedRecovery>>,
}

/// The crash-recovery state that one open established.
#[derive(Debug)]
pub struct OpenedRecovery {
    /// The record of this session.
    pub handle: RecoveryHandle,
    /// The claim, or the error of a lock file that could not be opened.
    pub scan: io::Result<RecoveryScan>,
}

/// What one reload target found on disk.
#[derive(Debug)]
pub enum ReloadOutcome {
    /// The file still holds the recorded state, so the buffer is current.
    Unchanged,
    /// The file changed, and the worker read its new text.
    Loaded(OpenedFile),
    /// The file changed while the buffer held unsaved changes.
    ///
    /// The worker read no content, because no reload may replace those changes.
    Conflict,
    /// The file no longer lies at the path of the buffer.
    Missing,
}

/// The completed check of one reload target.
#[derive(Debug)]
pub struct ReloadedBuffer {
    /// The buffer that the outcome belongs to.
    pub buffer: BufferId,
    /// The target that the worker checked.
    pub target: FileTarget,
    /// What the worker found, or the reason that it read no text.
    pub outcome: Result<ReloadOutcome, OpenError>,
}

/// The completed result of one file operation.
#[derive(Debug)]
pub enum FileResult {
    /// One load finished.
    Opened {
        /// The path that the user named.
        requested: WorktreeRelativePath,
        /// The loaded buffer, or the reason that kvim rejected the file.
        outcome: Result<OpenedFile, OpenError>,
    },
    /// One reload check finished, with one outcome for each target.
    Reloaded {
        /// The outcome of every checked buffer, in target order.
        buffers: Vec<ReloadedBuffer>,
    },
    /// One save finished.
    Saved {
        /// The buffer that the save belongs to.
        buffer: BufferId,
        /// The path that the user named.
        requested: FileTarget,
        /// The durable save outcome.
        outcome: DurableOutcome<SavedBuffer, SaveError>,
    },
    /// A save to a path leads to the file of its buffer, or names a buffer
    /// without a file, and its caller formats before that save. Nothing was
    /// written.
    FormatFirst {
        /// The buffer that the save belongs to.
        buffer: BufferId,
        /// The file that the path leads to.
        target: FileTarget,
    },
}

/// The new file state of one saved buffer.
#[derive(Debug)]
pub struct SavedBuffer {
    /// The canonical contained target that the save replaced.
    pub target: FileTarget,
    /// The observed state of the new file.
    pub identity: FileIdentity,
    /// The exact content written to the file.
    pub content: String,
    /// The number of bytes that the save wrote.
    pub bytes: u64,
    /// The number of lines in the saved snapshot.
    pub lines: usize,
    /// The buffer revision that produced the saved content.
    pub revision: BufferRevision,
}

impl FileRequest {
    /// Reports whether the operation changes the filesystem.
    ///
    /// A caller that reserved the mandatory event of a durable change submits a
    /// committing request, so a cancellation can never release that reservation
    /// after the write reached the filesystem. See `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_workspace::{FileRequest, ReloadRequest};
    /// # use kvim_settings::FileSettings;
    ///
    /// let reload = FileRequest::Reload(ReloadRequest {
    ///     targets: Vec::new(),
    ///     files: FileSettings::default(),
    ///     state_directory: None,
    /// });
    /// assert!(!reload.commits());
    /// ```
    #[must_use]
    pub const fn commits(&self) -> bool {
        match self {
            Self::Save(_) | Self::SaveAs(_) => true,
            Self::Open(_) | Self::Reload(_) => false,
        }
    }

    /// Runs the operation and returns its complete typed result.
    ///
    /// The call blocks. Run it on the bounded worker service only.
    #[must_use]
    pub fn run(self) -> FileResult {
        match self {
            Self::Open(request) => FileResult::Opened {
                outcome: open(&request),
                requested: request.path,
            },
            Self::Save(request) => {
                let buffer = request.buffer;
                let requested = request.target.clone();
                FileResult::Saved {
                    buffer,
                    outcome: write(request),
                    requested,
                }
            }
            Self::SaveAs(request) => {
                // The message names the path as the user wrote it, resolved or
                // not.
                let requested =
                    FileTarget::resolved(Arc::clone(&request.root), request.path.clone());
                let buffer = request.buffer;
                match write_as(request) {
                    SaveAs::Written(outcome) => FileResult::Saved {
                        buffer,
                        outcome,
                        requested,
                    },
                    SaveAs::FormatFirst(target) => FileResult::FormatFirst { buffer, target },
                }
            }
            Self::Reload(request) => FileResult::Reloaded {
                buffers: reload(&request),
            },
        }
    }
}

/// Checks every target of one reload request against its file.
fn reload(request: &ReloadRequest) -> Vec<ReloadedBuffer> {
    debug_assert!(
        request.targets.len() <= RELOAD_TARGETS_MAX,
        "the editor holds at most BUFFERS_MAX buffers, so it names at most that many targets"
    );
    request
        .targets
        .iter()
        .take(RELOAD_TARGETS_MAX)
        .map(|target| ReloadedBuffer {
            buffer: target.buffer,
            outcome: check(target, &request.files, request.state_directory.as_deref()),
            target: target.target.clone(),
        })
        .collect()
}

/// Checks one buffer against its file and reads the file when it must.
///
/// The read takes the same path as an ordinary open, so a reloaded buffer holds
/// exactly what an open of that file would hold, including its restored
/// persistent undo history.
fn check(
    target: &ReloadTarget,
    files: &FileSettings,
    state_directory: Option<&Path>,
) -> Result<ReloadOutcome, OpenError> {
    let current = file::identity(&target.target)?;
    if current.is_none() {
        // A file that no longer exists carries no text to read. The buffer holds
        // the only remaining copy, so it keeps its text and stays editable.
        return Ok(ReloadOutcome::Missing);
    }
    let change = match target.trigger {
        // The user asked for the read, so no comparison decides it.
        ReloadTrigger::Read => FileChange::Changed,
        ReloadTrigger::Refresh(recorded) | ReloadTrigger::Compare(recorded) => {
            FileIdentity::compare(recorded, current)
        }
    };
    match (change, target.trigger) {
        (FileChange::Unchanged, _) => Ok(ReloadOutcome::Unchanged),
        (FileChange::Missing, _) => Ok(ReloadOutcome::Missing),
        (FileChange::Changed, ReloadTrigger::Compare(_)) => Ok(ReloadOutcome::Conflict),
        (FileChange::Changed, ReloadTrigger::Refresh(_) | ReloadTrigger::Read) => {
            let opened = open_with_limit(
                &OpenRequest {
                    root: target.target.root_handle(),
                    path: target.target.relative_path().clone(),
                    files: *files,
                    state_directory: state_directory.map(Path::to_path_buf),
                    recovery: RecoveryLookup::Skip,
                },
                target.bytes_max,
            )?;
            if opened.target != target.target {
                return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
            }
            Ok(ReloadOutcome::Loaded(opened))
        }
    }
}

/// Loads one file and restores its persistent undo history.
fn open(request: &OpenRequest) -> Result<OpenedFile, OpenError> {
    let bytes_max = BufferBytesMax::new(request.files.max_file_bytes)
        .expect("settings are realized before file requests run");
    open_with_limit(request, bytes_max)
}

fn open_with_limit(
    request: &OpenRequest,
    bytes_max: BufferBytesMax,
) -> Result<OpenedFile, OpenError> {
    let loaded = file::load(&request.root, &request.path, &request.files)?;
    let text = TextBuffer::from_text(&loaded.text, bytes_max).map_err(|error| match error {
        LoadError::TooLarge { bytes, max_bytes } => OpenError::TooLarge { bytes, max_bytes },
    })?;
    let text = restore_undo(
        text,
        &loaded.text,
        &loaded.target,
        &request.files,
        request.state_directory.as_deref(),
    );
    // The claim is last, so a rejected open takes no name.
    let recovery = request
        .state_directory
        .as_ref()
        .filter(|_| request.recovery == RecoveryLookup::Claim && request.files.recovery_enabled)
        .map(|state| {
            let handle = RecoveryHandle::new(state.clone(), loaded.target.as_path().to_path_buf());
            let text_max = request
                .files
                .recovery_max_bytes
                .min(request.files.max_file_bytes);
            let scan = handle.claim(text_max);
            Box::new(OpenedRecovery { handle, scan })
        });
    Ok(OpenedFile {
        target: loaded.target,
        text,
        identity: loaded.identity,
        recovery,
    })
}

/// Returns the buffer with its persistent undo history, where one is usable.
///
/// An unreadable, unsupported, or invalidated undo file keeps the plain buffer,
/// because a rejected undo file must never fail the open.
fn restore_undo(
    text: TextBuffer,
    content: &str,
    target: &FileTarget,
    files: &FileSettings,
    state_directory: Option<&Path>,
) -> TextBuffer {
    let Some(state_directory) = state_directory.filter(|_| files.undo_file) else {
        return text;
    };
    close_state_directory(state_directory);
    let undo_path = undo_file::undo_file_path(state_directory, target);
    undo_file::read_record(&undo_path, content)
        .and_then(|record| record.restore(content, &text))
        .unwrap_or(text)
}

/// Saves one buffer and writes its persistent undo file.
fn write(request: SaveRequest) -> DurableOutcome<SavedBuffer, SaveError> {
    write_recorded(request, UndoFile::Write)
}

/// Resolves a named path and writes one buffer there.
///
/// A path that names the file of the buffer is a plain save. A buffer without
/// a file takes the path as its name, so the save writes its undo file. A copy
/// of a named buffer writes none.
fn write_as(request: SaveAsRequest) -> SaveAs {
    let notice = request.notice.clone();
    // A save that ends before the write changed nothing.
    let refused = |error| {
        notice.not_written();
        SaveAs::Written(DurableOutcome::Unchanged(error))
    };
    let resolved = match request.root.resolve(&request.path) {
        Ok(resolved) => resolved,
        Err(error) => return refused(error.into()),
    };
    let target = FileTarget::resolved(Arc::clone(&request.root), resolved.path().clone());
    let (expected, undo, copy) = match &request.own {
        Some((own, identity)) if *own == target => (*identity, UndoFile::Write, false),
        own => {
            if request.others.contains(&target) {
                return refused(SaveError::LoadedElsewhere);
            }
            let found = match request
                .root
                .directory()
                .metadata(target.relative_path().as_path())
            {
                Ok(metadata) if metadata.is_dir() => {
                    return refused(SaveError::Directory);
                }
                Ok(metadata) => Some(FileIdentity::from_metadata(&metadata)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                // The save meets the same failure and reports it.
                Err(_) => None,
            };
            if found.is_some() && request.intent != SaveIntent::Force {
                return refused(SaveError::Exists);
            }
            let undo = match own {
                None => UndoFile::Write,
                Some(_) => UndoFile::Keep,
            };
            (found, undo, true)
        }
    };
    // A copy keeps the buffer as it is, so no format runs for it.
    let own_or_name = !copy || request.own.is_none();
    if request.format_first && own_or_name {
        notice.not_written();
        return SaveAs::FormatFirst(target);
    }
    let outcome = write_recorded(
        SaveRequest {
            buffer: request.buffer,
            target,
            content: request.content,
            revision: request.revision,
            expected,
            intent: request.intent,
            snapshot: request.snapshot,
            files: request.files,
            state_directory: request.state_directory,
            notice: request.notice,
        },
        undo,
    );
    SaveAs::Written(match outcome {
        // A file appeared at a free path while the save ran.
        DurableOutcome::Unchanged(SaveError::Conflict { .. }) if copy => {
            DurableOutcome::Unchanged(SaveError::Exists)
        }
        outcome => outcome,
    })
}

/// The end of one save to a path.
enum SaveAs {
    Written(DurableOutcome<SavedBuffer, SaveError>),
    FormatFirst(FileTarget),
}

/// Whether a committed save also writes the persistent undo file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UndoFile {
    Write,
    /// A copy of another file leaves the undo file of that path as it is.
    Keep,
}

fn write_recorded(request: SaveRequest, undo: UndoFile) -> DurableOutcome<SavedBuffer, SaveError> {
    let saved = match file::save_noting(
        &request.target,
        &request.content,
        request.expected,
        request.intent,
        &request.files,
        request.state_directory.as_deref(),
        &request.notice,
    ) {
        DurableOutcome::Unchanged(error) => return DurableOutcome::Unchanged(error),
        DurableOutcome::Indeterminate(report) => return DurableOutcome::Indeterminate(report),
        DurableOutcome::Committed(saved) => saved,
    };
    if let Some(state_directory) = request
        .state_directory
        .as_deref()
        .filter(|_| request.files.undo_file && undo == UndoFile::Write)
    {
        close_state_directory(state_directory);
        // The undo file is an accelerator, not part of the save. A failure here
        // leaves the saved file correct.
        undo_file::write_record(
            &undo_file::undo_file_path(state_directory, &saved.target),
            &UndoRecord::capture(&request.snapshot),
            &request.content,
        );
    }
    let bytes = request.content.len() as u64;
    DurableOutcome::Committed(SavedBuffer {
        target: saved.target,
        identity: saved.identity,
        content: request.content,
        bytes,
        lines: request.snapshot.line_count(),
        revision: request.revision,
    })
}
