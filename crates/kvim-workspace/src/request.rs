//! The file operations that the editor hands to the bounded worker service.
//!
//! One [`FileRequest`] holds every value that the operation needs, so the
//! worker never reads editor state. One [`FileResult`] holds the complete
//! candidate, so the event loop applies it as one transition. See
//! `docs/responsiveness.md`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use kvim_core::{
    BufferRevision, LineDifference, TextBuffer, ThreeWayMerge, line_difference, merge_three_way,
};
use kvim_path::{WorktreeConfinementError, WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;

use crate::durable::DurableOutcome;

use super::buffer::BufferId;
use super::file::{self, FileChange, FileIdentity, FileTarget, LoadRefusal, OpenError, SaveError};
use super::recovery::{RecoveryHandle, RecoveryScan};
use super::undo_file::{self, UndoFileError, UndoRecord};
use crate::file::{Body, LargeBody, LoadProgress, LoadedFile, SaveIntent, WriteNotice};
use crate::named::real_path;
use crate::open::close_state_directory;
use crate::paged::{IndexOutcome, LargeFile, WorkerPages, open_large};
use crate::paged::{LargeChange, LargeCheck, LargeSave, LargeSaved, open_large_target};

/// The path of one open or one save, as the caller means it.
///
/// The variant is the border of the request: a contained path never reaches a
/// file outside the root, also through a link.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilePath {
    /// A path below the root. A link that leaves the root is refused.
    Contained(WorktreeRelativePath),
    /// Any path that the user named. A relative one starts at the root.
    Named(PathBuf),
}

impl FilePath {
    /// Returns the path as an absolute one, without any resolution.
    #[must_use]
    pub fn absolute(&self, root: &WorktreeRoot) -> PathBuf {
        match self {
            Self::Contained(path) => root.as_path().join(path.as_path()),
            Self::Named(path) => root.as_path().join(path),
        }
    }

    /// Returns the part that names the file.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        match self {
            Self::Contained(path) => path.as_path(),
            Self::Named(path) => path,
        }
    }
}

/// One file to load into a new buffer.
#[derive(Clone, Debug)]
pub struct OpenRequest {
    /// The capability root that owns the file access.
    pub root: Arc<WorktreeRoot>,
    /// The path that the user named.
    pub path: FilePath,
    /// The load and save policy of this editor.
    pub files: FileSettings,
    /// The state directory that the caller injects. It holds the persistent
    /// undo files and the crash-recovery records. Without it, the open reads
    /// neither.
    pub state_directory: Option<PathBuf>,
    /// Whether the open takes a recovery record name.
    pub recovery: RecoveryLookup,
    /// The read bytes of the file, which the owner of the request shows.
    pub progress: LoadProgress,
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
    /// The buffer copy that produces the persistent undo file. The save of a
    /// large buffer writes its pieces.
    pub snapshot: TextBuffer,
    /// The file side of a large buffer. `content` is empty then.
    pub large: Option<LargeSave>,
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
    /// The path that the user named.
    pub path: FilePath,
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
    /// The buffer copy that produces the persistent undo file. The save of a
    /// large buffer writes its pieces.
    pub snapshot: TextBuffer,
    /// The file side of a large buffer. `content` is empty then.
    pub large: Option<LargeSave>,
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

/// What one reload target asks the worker to do with its file.
///
/// The event loop owns the unsaved state of a buffer, so it selects the trigger
/// before the request leaves. A buffer with unsaved changes can therefore never
/// reach the reading variants at all. See `docs/files.md`.
#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "the loop builds one trigger for each loaded buffer and moves it once, so the size \
              gap of the snapshot costs one copy"
)]
pub enum ReloadTrigger {
    /// Read the file only when it differs from this recorded identity.
    ///
    /// The buffer holds no unsaved change, so the outside change may apply to
    /// it. The worker computes the line difference against `text`, a snapshot
    /// of the buffer, so the event loop applies it as one undo step. See
    /// `docs/changes.md`.
    Refresh {
        /// The file state that the buffer recorded.
        recorded: Option<FileIdentity>,
        /// The snapshot of the buffer text that the difference starts from.
        text: TextBuffer,
    },
    /// Read the file only when it differs from this recorded identity, and
    /// merge it into the unsaved lines of the buffer.
    ///
    /// The worker merges the change from `base`, the text of the last load or
    /// save, to the file into `text`, a snapshot of the buffer. The event loop
    /// applies the outside part as one undo step (D-020). See
    /// `docs/changes.md`.
    Merge {
        /// The file state that the buffer recorded.
        recorded: Option<FileIdentity>,
        /// The text of the last load or save of the buffer.
        base: TextBuffer,
        /// The snapshot of the buffer text that the merge applies to.
        text: TextBuffer,
    },
    /// Compare the file with this recorded identity and read no content.
    ///
    /// The buffer holds unsaved changes and no base text, so no merge can
    /// keep them, and the editor reports the external change instead.
    Compare(Option<FileIdentity>),
    /// Read the file whatever its identity holds, because the user asked.
    Read,
    /// Compare the file of a large buffer with its open file, and read no
    /// text. See `docs/large-files.md`.
    Large(LargeCheck),
}

/// One buffer that a reload request checks against its file.
#[derive(Clone, Debug)]
pub struct ReloadTarget {
    /// The buffer that the outcome belongs to.
    pub buffer: BufferId,
    /// The validated canonical target that the buffer holds.
    pub target: FileTarget,
    /// What the worker does with the file.
    pub trigger: ReloadTrigger,
}

/// The buffers to check against their files.
#[derive(Debug)]
pub struct ReloadRequest {
    /// The buffers to check: one target for each loaded buffer.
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
    /// The file side of a large file, whose `text` holds the paged storage.
    pub large: Option<Box<LargeFile>>,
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
    /// The file of a clean buffer changed, and the worker computed the change.
    Followed(OutsideChange),
    /// The file of a buffer with unsaved changes changed, and the worker merged
    /// it into them.
    Merged(MergedChange),
    /// The file changed during the read, so the read gives no result.
    ///
    /// The write that changed it sends another watch burst.
    Unsettled,
    /// The file changed while the buffer held unsaved changes.
    ///
    /// The worker read no content, because no reload may replace those changes.
    Conflict,
    /// The file no longer lies at the path of the buffer.
    Missing,
    /// The file of a large buffer grew. The index pass reads the new part.
    Grown(FileIdentity),
    /// The file of a large buffer changed in place or became shorter, and the
    /// buffer cannot follow it. Its pages can hold other bytes now.
    Untrusted,
}

/// The outside change of one clean buffer, computed against its snapshot.
#[derive(Debug)]
pub struct OutsideChange {
    /// The hunks and the transaction from the snapshot to the file text.
    pub difference: LineDifference,
    /// The text of the file, whose load state the buffer takes.
    pub file: TextBuffer,
    /// The file state that the read observed.
    pub identity: Option<FileIdentity>,
}

/// The outside change of one buffer with unsaved changes, merged into them.
#[derive(Debug)]
pub struct MergedChange {
    /// The applied hunks, the conflicts, and the transaction for the snapshot.
    pub merge: ThreeWayMerge,
    /// The text of the file, which becomes the base text of the buffer.
    pub file: TextBuffer,
    /// The file state that the read observed.
    pub identity: Option<FileIdentity>,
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
        requested: FilePath,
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
        /// The path that a message names.
        requested: PathBuf,
        /// The file that the save wrote or tried to write, or `None` for a
        /// named path that was refused before it gave one.
        target: Option<FileTarget>,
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
    /// The exact content written to the file. It is empty for a large buffer.
    pub content: String,
    /// The new file of a large buffer.
    pub large: Option<LargeSaved>,
    /// The number of bytes that the save wrote.
    pub bytes: u64,
    /// The number of lines in the saved snapshot.
    pub lines: usize,
    /// The buffer revision that produced the saved content.
    pub revision: BufferRevision,
    /// The reason that the undo file was not written, when the save asked for
    /// one. The save itself succeeded, so the host reports this as a warning
    /// and keeps the in-memory undo history.
    pub undo_warning: Option<UndoFileError>,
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
                outcome: request.open(),
                requested: request.path,
            },
            Self::Save(request) => {
                let buffer = request.buffer;
                let target = request.target.clone();
                FileResult::Saved {
                    buffer,
                    outcome: write(request),
                    requested: target.as_path().to_path_buf(),
                    target: Some(target),
                }
            }
            Self::SaveAs(request) => {
                // The message names the path as the user wrote it, resolved or
                // not.
                let requested = request.path.absolute(&request.root);
                let buffer = request.buffer;
                match write_as(request) {
                    SaveAs::Written { target, outcome } => FileResult::Saved {
                        buffer,
                        outcome,
                        requested,
                        target,
                    },
                    SaveAs::FormatFirst(target) => FileResult::FormatFirst { buffer, target },
                }
            }
            Self::Reload(request) => FileResult::Reloaded {
                buffers: request.reload(),
            },
        }
    }
}

impl ReloadRequest {
    /// Checks every target of one reload request against its file.
    fn reload(&self) -> Vec<ReloadedBuffer> {
        self.targets
            .iter()
            .map(|target| ReloadedBuffer {
                buffer: target.buffer,
                outcome: target.check(&self.files, self.state_directory.as_deref()),
                target: target.target.clone(),
            })
            .collect()
    }
}

impl ReloadTarget {
    /// Checks one buffer against its file and reads the file when it must.
    ///
    /// The read takes the same path as an ordinary open, so a reloaded buffer holds
    /// exactly what an open of that file would hold, including its restored
    /// persistent undo history.
    fn check(
        &self,
        files: &FileSettings,
        state_directory: Option<&Path>,
    ) -> Result<ReloadOutcome, OpenError> {
        let current = self.target.identity()?;
        let change = match self.trigger {
            // A file that does not exist carries no text to read. The buffer holds
            // the only copy, so it keeps its text and stays editable.
            ReloadTrigger::Read if current.is_none() => FileChange::Missing,
            // The user asked for the read, so no comparison decides it.
            ReloadTrigger::Read => FileChange::Changed,
            // The comparison also answers for a path without a file. A buffer of a
            // new file that is not saved yet recorded no file, so it is unchanged.
            ReloadTrigger::Refresh { recorded, .. }
            | ReloadTrigger::Merge { recorded, .. }
            | ReloadTrigger::Compare(recorded) => FileIdentity::compare(recorded, current),
            ReloadTrigger::Large(ref check) => {
                return match (check.classify(current), check.modified) {
                    (LargeChange::Unchanged, _) => Ok(ReloadOutcome::Unchanged),
                    (LargeChange::Missing, _) => Ok(ReloadOutcome::Missing),
                    (LargeChange::Grown(identity), _) => Ok(ReloadOutcome::Grown(identity)),
                    (LargeChange::Replaced, true) => Ok(ReloadOutcome::Conflict),
                    (LargeChange::Replaced | LargeChange::InPlace, false) => self
                        .read_again(files, state_directory)
                        .map(ReloadOutcome::Loaded),
                    (LargeChange::InPlace, true) | (LargeChange::Shrunk, _) => {
                        Ok(ReloadOutcome::Untrusted)
                    }
                };
            }
        };
        match (change, &self.trigger) {
            (FileChange::Unchanged, _) => Ok(ReloadOutcome::Unchanged),
            (FileChange::Missing, _) => Ok(ReloadOutcome::Missing),
            (FileChange::Changed, ReloadTrigger::Compare(_)) => Ok(ReloadOutcome::Conflict),
            (FileChange::Changed, ReloadTrigger::Refresh { text, .. }) => {
                Ok(match self.read_settled(current, files)? {
                    Settled::Read(file, identity) => ReloadOutcome::Followed(OutsideChange {
                        difference: line_difference(text, &file),
                        file: *file,
                        identity,
                    }),
                    Settled::Changing => ReloadOutcome::Unsettled,
                    // The file grew above the threshold. No line difference of a
                    // large file exists, so the clean buffer opens it again.
                    Settled::Large => {
                        ReloadOutcome::Loaded(self.read_again(files, state_directory)?)
                    }
                })
            }
            (FileChange::Changed, ReloadTrigger::Merge { base, text, .. }) => {
                Ok(match self.read_settled(current, files)? {
                    Settled::Read(file, identity) => ReloadOutcome::Merged(MergedChange {
                        merge: merge_three_way(base, text, &file),
                        file: *file,
                        identity,
                    }),
                    Settled::Changing => ReloadOutcome::Unsettled,
                    // A merge reads the whole text, which a large file has not.
                    Settled::Large => ReloadOutcome::Conflict,
                })
            }
            (FileChange::Changed, ReloadTrigger::Read) => self
                .read_again(files, state_directory)
                .map(ReloadOutcome::Loaded),
            (_, ReloadTrigger::Large(_)) => unreachable!("the check of a large buffer returned"),
        }
    }

    /// Reads the file of the target as an open does. A file above the
    /// threshold opens with the paged storage.
    fn read_again(
        &self,
        files: &FileSettings,
        state_directory: Option<&Path>,
    ) -> Result<OpenedFile, OpenError> {
        let loaded = match self.target.load_target(files) {
            Err(LoadRefusal::Large) => {
                let (text, identity, large) = open_large_target(&self.target, state_directory)?;
                let text = restore_large_undo(text, &self.target, &large, files, state_directory);
                return Ok(OpenedFile {
                    target: self.target.clone(),
                    text,
                    identity: Some(identity),
                    recovery: None,
                    large: Some(Box::new(large)),
                });
            }
            Err(LoadRefusal::Open(error)) => return Err(error),
            Ok(loaded) => loaded,
        };
        let opened = opened(loaded, files, state_directory, RecoveryLookup::Skip)?;
        if opened.target != self.target {
            return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
        }
        Ok(opened)
    }

    /// Reads the changed file of a buffer and returns its text and identity.
    ///
    /// The file identity before the read, during it, and after it must agree.
    /// A difference means that a writer still works on the file, so the read
    /// gives `Changing`, and the next burst checks the file again.
    fn read_settled(
        &self,
        before: Option<FileIdentity>,
        files: &FileSettings,
    ) -> Result<Settled, OpenError> {
        let loaded = match self.target.load_target(files) {
            Err(LoadRefusal::Large) => return Ok(Settled::Large),
            Err(LoadRefusal::Open(error)) => return Err(error),
            Ok(loaded) => loaded,
        };
        if loaded.target != self.target {
            return Err(OpenError::Confinement(WorktreeConfinementError::Replaced));
        }
        let after = self.target.identity()?;
        if before != loaded.identity || after != loaded.identity {
            return Ok(Settled::Changing);
        }
        Ok(Settled::Read(
            Box::new(TextBuffer::from_text(&loaded.text)),
            loaded.identity,
        ))
    }
}

/// What the read of the changed file of a whole buffer found.
enum Settled {
    /// The text of the file and the state that the read observed.
    Read(Box<TextBuffer>, Option<FileIdentity>),
    /// A writer still works on the file.
    Changing,
    /// The file is above the large-file threshold now.
    Large,
}

impl OpenRequest {
    /// Loads one file and restores its persistent undo history.
    fn open(&self) -> Result<OpenedFile, OpenError> {
        let loaded = match &self.path {
            FilePath::Contained(path) => {
                file::load_reporting(&self.root, path, &self.files, &self.progress)
            }
            FilePath::Named(_) => file::load_named_reporting(
                &self.root,
                &self.path.absolute(&self.root),
                &self.files,
                &self.progress,
            ),
        };
        let loaded = match loaded {
            // A file above the threshold opens with the paged storage. Its
            // recovery record stores changes only (D-046).
            Err(LoadRefusal::Large) => {
                let (target, text, identity, large) =
                    open_large(&self.root, &self.path, self.state_directory.as_deref())?;
                let state = self.state_directory.as_deref();
                let text = restore_large_undo(text, &target, &large, &self.files, state);
                let recovery = claim_recovery(
                    &target,
                    &self.files,
                    self.state_directory.as_deref(),
                    self.recovery,
                );
                return Ok(OpenedFile {
                    target,
                    text,
                    identity: Some(identity),
                    recovery,
                    large: Some(Box::new(large)),
                });
            }
            Err(LoadRefusal::Open(error)) => return Err(error),
            Ok(loaded) => loaded,
        };
        opened(
            loaded,
            &self.files,
            self.state_directory.as_deref(),
            self.recovery,
        )
    }
}

fn opened(
    loaded: LoadedFile,
    files: &FileSettings,
    state_directory: Option<&Path>,
    lookup: RecoveryLookup,
) -> Result<OpenedFile, OpenError> {
    let text = TextBuffer::from_text(&loaded.text);
    let text = restore_undo(text, &loaded.text, &loaded.target, files, state_directory);
    // The claim is last, so a rejected open takes no name.
    let recovery = claim_recovery(&loaded.target, files, state_directory, lookup);
    Ok(OpenedFile {
        target: loaded.target,
        text,
        identity: loaded.identity,
        recovery,
        large: None,
    })
}

/// Claims the recovery name of one opened file and lists its other records.
fn claim_recovery(
    target: &FileTarget,
    files: &FileSettings,
    state_directory: Option<&Path>,
    lookup: RecoveryLookup,
) -> Option<Box<OpenedRecovery>> {
    state_directory
        .filter(|_| lookup == RecoveryLookup::Claim && files.recovery_enabled)
        .map(|state| {
            let handle = RecoveryHandle::new(state.to_path_buf(), target.as_path().to_path_buf());
            let scan = handle.claim();
            Box::new(OpenedRecovery { handle, scan })
        })
}

/// Returns the large buffer with its persistent undo history, where one is
/// usable and the open ended the load. A longer load restores it at its end.
fn restore_large_undo(
    text: TextBuffer,
    target: &FileTarget,
    large: &LargeFile,
    files: &FileSettings,
    state_directory: Option<&Path>,
) -> TextBuffer {
    let complete = matches!(large.end, Some(IndexOutcome::Complete { .. }));
    let (Some(state_directory), Some(paged)) = (
        state_directory.filter(|_| files.undo_file && complete),
        text.paged_text(),
    ) else {
        return text;
    };
    let pages = WorkerPages::new(
        Arc::clone(&large.file),
        paged.index().clone(),
        Some(Arc::clone(&large.pages)),
        CancellationToken::new(),
    );
    let undo_path = undo_file::undo_file_path(state_directory, target);
    undo_file::restore_large_record(&undo_path, &text.with_page_source(Arc::new(pages)))
        .map_or(text, |restored| {
            restored.with_page_source(Arc::clone(&large.pages) as _)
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
        .and_then(|record| record.restore(content))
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
    let refused = |target, error| {
        notice.not_written();
        SaveAs::Written {
            target,
            outcome: DurableOutcome::Unchanged(error),
        }
    };
    let target = match resolve_save(&request.root, &request.path) {
        Ok(target) => target,
        Err(error) => return refused(None, error),
    };
    let (expected, undo, copy) = match &request.own {
        Some((own, identity)) if *own == target => (*identity, UndoFile::Write, false),
        own => {
            if request.others.contains(&target) {
                return refused(Some(target), SaveError::LoadedElsewhere);
            }
            let found = match target.metadata() {
                Ok(Some(metadata)) if metadata.is_dir() => {
                    return refused(Some(target), SaveError::Directory);
                }
                Ok(metadata) => metadata.as_ref().map(FileIdentity::from_metadata),
                // The save meets the same failure and reports it.
                Err(_) => None,
            };
            if found.is_some() && request.intent != SaveIntent::Force {
                return refused(Some(target), SaveError::Exists);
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
            target: target.clone(),
            content: request.content,
            revision: request.revision,
            expected,
            intent: request.intent,
            snapshot: request.snapshot,
            large: request.large,
            files: request.files,
            state_directory: request.state_directory,
            notice: request.notice,
        },
        undo,
    );
    SaveAs::Written {
        target: Some(target),
        outcome: match outcome {
            // A file appeared at a free path while the save ran.
            DurableOutcome::Unchanged(SaveError::Conflict { .. }) if copy => {
                DurableOutcome::Unchanged(SaveError::Exists)
            }
            outcome => outcome,
        },
    }
}

/// Returns the file that a save to one path writes.
fn resolve_save(root: &Arc<WorktreeRoot>, path: &FilePath) -> Result<FileTarget, SaveError> {
    Ok(match path {
        FilePath::Contained(contained) => {
            let resolved = root.resolve(contained)?;
            FileTarget::resolved(Arc::clone(root), resolved.path().clone())
        }
        FilePath::Named(_) => FileTarget::of_real_path(root, real_path(&path.absolute(root))?)?,
    })
}

/// The end of one save to a path.
#[expect(
    clippy::large_enum_variant,
    reason = "one save builds one value and moves it once, so the size gap of the outcome costs \
              one copy"
)]
enum SaveAs {
    Written {
        target: Option<FileTarget>,
        outcome: DurableOutcome<SavedBuffer, SaveError>,
    },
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
    let large = request
        .snapshot
        .paged_text()
        .zip(request.large.as_ref())
        .map(|(text, save)| LargeBody::new(text, save, &request.notice));
    let body = large
        .as_ref()
        .map_or(Body::Text(&request.content), Body::Large);
    let undo_directory = request
        .state_directory
        .as_deref()
        .filter(|_| request.files.undo_file && undo == UndoFile::Write);
    // The steps of a large buffer read the old file, which a write in place
    // replaces. So their texts are read in front of the save.
    let large_undo = undo_directory
        .filter(|_| large.is_some())
        .map(|_| UndoRecord::capture_large(&request.snapshot));
    let saved = match request.target.save_noting(
        body,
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
    let bytes = match &large {
        Some(_) => saved.identity.len_bytes,
        None => request.content.len() as u64,
    };
    let large = large.and_then(LargeBody::finish);
    let undo_warning = undo_directory.and_then(|state_directory| {
        close_state_directory(state_directory);
        let undo_path = undo_file::undo_file_path(state_directory, &saved.target);
        // The undo file is an accelerator, not part of the save. A failure
        // here leaves the saved file correct, and the caller reports it.
        match (&large, large_undo) {
            (Some(new), Some(record)) => {
                // A write in place ended the history of the buffer.
                let record = record.ok().filter(|_| !new.in_place);
                let record = record.unwrap_or_else(UndoRecord::empty);
                undo_file::write_large_record(&undo_path, &record, &new.index).err()
            }
            (None, None) => undo_file::write_record(
                &undo_path,
                &UndoRecord::capture(&request.snapshot),
                &request.content,
            )
            .err(),
            // The save returned no new file, so no record describes it.
            _ => None,
        }
    });
    DurableOutcome::Committed(SavedBuffer {
        target: saved.target,
        identity: saved.identity,
        content: request.content,
        large,
        bytes,
        lines: request.snapshot.line_count(),
        revision: request.revision,
        undo_warning,
    })
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
