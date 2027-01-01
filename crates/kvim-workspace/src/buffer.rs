//! Buffer identity and the loaded buffer list.
//!
//! A buffer keeps its identity while it stays loaded. Windows, registers, and
//! later language sessions refer to a buffer by identity, never by path. See
//! `docs/files.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvim_core::{BufferRevision, EditError, EditTransaction, TextBuffer, ThreeWayMerge};
use kvim_path::WorktreeRoot;

use super::file::{FileIdentity, FileTarget, render_content};
use super::mutation::{BufferPathUpdate, OpenBuffer};
use super::paged::LargeSaved;
use super::recovery::RecoveryBaseline;

/// The name of a buffer that holds no file.
pub const SCRATCH_BUFFER_NAME: &str = "[Scratch]";

/// The stable identity of one loaded buffer.
///
/// The identity never changes while the buffer stays loaded. A rename changes
/// the path of the buffer and keeps the identity.
///
/// # Examples
///
/// ```
/// use kvim_workspace::BufferId;
///
/// assert_ne!(BufferId::new(1), BufferId::new(2));
/// assert_eq!(BufferId::new(7).get(), 7);
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BufferId(u32);

impl BufferId {
    /// Creates a buffer identity from its value.
    #[must_use]
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Returns the identity value.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// What another program did to the file of one buffer.
///
/// The marker exists only while kvim cannot make the buffer current again: the
/// buffer holds unsaved changes that no reload may replace, or the file is
/// gone. The buffer stays fully editable in both states. See `docs/files.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExternalChange {
    /// The file changed while the buffer held unsaved changes.
    Changed,
    /// The file no longer lies at the path of the buffer.
    Missing,
}

/// Whether a successful file write still describes the live buffer text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveApplyOutcome {
    /// The live buffer still holds the saved version and is now clean.
    Current,
    /// The live buffer has newer edits and remains dirty.
    Stale,
}

/// Whether the text history's saved position still describes the file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryBaseline {
    /// The text history and file agree about the saved position.
    Current,
    /// A stale save wrote another text version, so no history position is clean.
    Invalidated,
}

/// One loaded buffer with its path, its file identity, and its text.
///
/// The file identity is the state that kvim observed at load time or after the
/// last successful save. The save path compares it with the current file before
/// it replaces that file, and the reload path compares it before it replaces
/// the buffer text.
#[derive(Debug)]
pub struct FileBuffer {
    text: TextBuffer,
    path: Option<PathBuf>,
    target: Option<FileTarget>,
    name: String,
    identity: Option<FileIdentity>,
    history_baseline: HistoryBaseline,
    recovery_baseline: RecoveryBaseline,
    /// The text of a large file at its baseline. Its recovery record stores the
    /// changes from it (D-046). The copy shares every piece with the text.
    recovery_base: Option<TextBuffer>,
    /// What another program did to the file that kvim could not follow.
    external: Option<ExternalChange>,
    /// The text of the last load or save, which a merge starts from.
    ///
    /// The rope shares its storage with the buffer text. A buffer without a
    /// file and a restored buffer hold none (D-020).
    base: Option<TextBuffer>,
    /// Whether a merge kept the lines of the user against a change of the
    /// file since the last load or save. The session owns the lines of each
    /// conflict, because they move with the edits of the user.
    open_conflict: bool,
}

impl FileBuffer {
    /// Creates an empty buffer that holds no file.
    #[must_use]
    pub fn scratch() -> Self {
        let text = TextBuffer::from_text("");
        Self::generated(SCRATCH_BUFFER_NAME, text)
    }

    /// Creates a buffer over generated text that holds no file.
    ///
    /// The `name` names the buffer in the winbar, exactly as
    /// [`FileBuffer::scratch`] names its own. The buffer holds no path, so it
    /// stays an ordinary scratch buffer: the user edits it and closes it, and a
    /// save asks for a file name first.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    /// use kvim_workspace::FileBuffer;
    ///
    /// let text = TextBuffer::from_text("one\n");
    /// let buffer = FileBuffer::generated("[Logs]", text);
    /// assert_eq!(buffer.name(), "[Logs]");
    /// assert_eq!(buffer.path(), None);
    /// assert!(!buffer.is_modified());
    /// ```
    #[must_use]
    pub fn generated(name: impl Into<String>, text: TextBuffer) -> Self {
        Self {
            text,
            path: None,
            target: None,
            name: name.into(),
            identity: None,
            history_baseline: HistoryBaseline::Current,
            recovery_baseline: RecoveryBaseline::Missing,
            recovery_base: None,
            external: None,
            base: None,
            open_conflict: false,
        }
    }

    /// Creates a buffer over one loaded file.
    ///
    /// The identity is `None` while the path holds no file yet, so the first
    /// save writes a new file.
    #[must_use]
    pub fn loaded(text: TextBuffer, target: FileTarget, identity: Option<FileIdentity>) -> Self {
        let path = target.as_path().to_path_buf();
        let name = display_name(&path);
        // A large buffer has no merge base, which needs the complete text. Its
        // recovery baseline is the identity of the file (D-046).
        let recovery_baseline = match (identity, text.paged_text()) {
            (None, _) => RecoveryBaseline::Missing,
            (Some(identity), Some(paged)) => RecoveryBaseline::large(&identity, paged.index()),
            (Some(_), None) => RecoveryBaseline::saved(&loaded_content(&text)),
        };
        let recovery_base = text
            .is_large()
            .then(|| text.snapshot())
            .filter(|_| identity.is_some());
        let base = (!text.is_large()).then(|| text.snapshot());
        Self {
            text,
            path: Some(path),
            target: Some(target),
            name,
            identity,
            history_baseline: HistoryBaseline::Current,
            recovery_baseline,
            recovery_base,
            external: None,
            base,
            open_conflict: false,
        }
    }

    /// Returns the disk state that a recovery record expects.
    #[must_use]
    pub const fn recovery_baseline(&self) -> &RecoveryBaseline {
        &self.recovery_baseline
    }

    /// Returns the text of a large file at its recovery baseline, or `None`
    /// for a whole file.
    #[must_use]
    pub const fn recovery_base(&self) -> Option<&TextBuffer> {
        self.recovery_base.as_ref()
    }

    /// Returns the text of the buffer.
    #[must_use]
    pub const fn text(&self) -> &TextBuffer {
        &self.text
    }

    /// Returns the text of the buffer for one edit transaction.
    pub fn text_mut(&mut self) -> &mut TextBuffer {
        &mut self.text
    }

    /// Returns the file path, or `None` for a scratch buffer.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the validated file target, or `None` for a scratch buffer.
    #[must_use]
    pub const fn target(&self) -> Option<&FileTarget> {
        self.target.as_ref()
    }

    /// Returns the short name that the winbar and the messages show.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the file identity of the last load or save.
    #[must_use]
    pub const fn identity(&self) -> Option<FileIdentity> {
        self.identity
    }

    /// Returns the file identity that a checked save expects.
    ///
    /// An open merge conflict expects no file, so a checked save asks before
    /// it replaces the lines of the file that the merge did not take (D-009).
    #[must_use]
    pub fn save_expectation(&self) -> Option<FileIdentity> {
        if !self.open_conflict {
            self.identity
        } else {
            None
        }
    }

    /// Returns the text of the last load or save, which a merge starts from.
    ///
    /// The value is `None` for a buffer without a file and for a restored
    /// buffer until its next save or reload. See `docs/changes.md`.
    #[must_use]
    pub const fn base(&self) -> Option<&TextBuffer> {
        self.base.as_ref()
    }

    /// Forgets the base text, because the text no longer starts from it.
    ///
    /// A restored buffer holds the text of a recovery record, which may start
    /// from another file state, so it merges nothing (D-020).
    pub fn forget_base(&mut self) {
        self.base = None;
    }

    /// Reports whether a merge kept the lines of the user against a change
    /// of the file since the last load or save.
    ///
    /// A save or a reload ends every conflict.
    #[must_use]
    pub const fn has_open_conflict(&self) -> bool {
        self.open_conflict
    }

    /// Reports whether the buffer differs from the last saved state.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.history_baseline == HistoryBaseline::Invalidated || self.text.is_modified()
    }

    /// Returns what another program did to the file that kvim could not follow.
    ///
    /// The value is `None` while no unresolved external change is recorded.
    /// A successful reload or save clears the marker.
    #[must_use]
    pub const fn external_change(&self) -> Option<ExternalChange> {
        self.external
    }

    /// Records what another program did to the file of this buffer.
    ///
    /// The buffer keeps its text and stays editable, because that text is the
    /// only copy that kvim can still write.
    pub const fn mark_external_change(&mut self, change: ExternalChange) {
        self.external = Some(change);
    }

    /// Forgets the file state that the buffer recorded, because another file
    /// took its path.
    ///
    /// The buffer then records no file at its path. Each file there counts as
    /// another file, whatever its size and time, so a checked save asks before
    /// it replaces one (D-009).
    pub const fn forget_identity(&mut self) {
        self.identity = None;
    }

    /// Gives the buffer the path that a workspace mutation created.
    ///
    /// The identity of the buffer never changes, and the file identity stays
    /// valid, because a rename or a move keeps the content of the file.
    pub fn set_path(&mut self, path: PathBuf) {
        self.name = display_name(&path);
        self.target = self
            .target
            .as_ref()
            .and_then(|target| target.retarget(&path));
        self.path = Some(path);
    }

    /// Applies the file state from one successful save.
    ///
    /// The target and file identity always advance to the written file. The
    /// recovery baseline always advances to the exact written content. The
    /// dirty state clears only while the live text still has `saved_revision`.
    pub fn apply_save(
        &mut self,
        target: FileTarget,
        identity: FileIdentity,
        saved_revision: BufferRevision,
        saved_content: &str,
    ) -> SaveApplyOutcome {
        self.name = display_name(target.as_path());
        self.path = Some(target.as_path().to_path_buf());
        self.target = Some(target);
        self.identity = Some(identity);
        self.recovery_baseline = RecoveryBaseline::saved(saved_content);
        self.external = None;
        self.open_conflict = false;
        if self.text.revision() != saved_revision {
            self.history_baseline = HistoryBaseline::Invalidated;
            // The file holds an older text. A text above the limit cannot
            // occur, because the buffer held it, and it merges nothing.
            self.base = Some(TextBuffer::from_text(saved_content));
            return SaveApplyOutcome::Stale;
        }
        debug_assert!(
            render_content(&self.text).is_ok_and(|content| content == saved_content),
            "a current save result carries the content of its buffer revision"
        );
        self.history_baseline = HistoryBaseline::Current;
        self.text.mark_saved();
        self.base = Some(self.text.snapshot());
        SaveApplyOutcome::Current
    }

    /// Applies the file state from one successful save of a large buffer.
    ///
    /// The target and the file identity always advance to the written file.
    /// While the live text still has `saved_revision`, it then reads the new
    /// file through the page cache of `saved`, and it is clean. The undo
    /// history stays, except behind a write into the old file itself.
    pub fn apply_large_save(
        &mut self,
        target: FileTarget,
        identity: FileIdentity,
        saved_revision: BufferRevision,
        saved: &LargeSaved,
    ) -> SaveApplyOutcome {
        self.name = display_name(target.as_path());
        self.path = Some(target.as_path().to_path_buf());
        self.target = Some(target);
        self.identity = Some(identity);
        self.external = None;
        self.open_conflict = false;
        self.recovery_baseline = RecoveryBaseline::large(&identity, &saved.index);
        let current = self.text.revision() == saved_revision;
        let Some(paged) = self.text.paged_text_mut().filter(|_| current) else {
            self.history_baseline = HistoryBaseline::Invalidated;
            // No state of the buffer holds the saved text, so its recovery
            // record has no text to store its changes from.
            self.recovery_base = None;
            return SaveApplyOutcome::Stale;
        };
        paged.replace_file(saved.index.clone(), Arc::clone(&saved.pages) as _);
        if saved.in_place {
            paged.forget_history();
        }
        self.history_baseline = HistoryBaseline::Current;
        self.recovery_base = Some(self.text.snapshot());
        SaveApplyOutcome::Current
    }

    /// Replaces the buffer with the text that its file holds now.
    ///
    /// The buffer identity, the path, and the name stay, because the reload
    /// reads the same file. The text of the file becomes the saved state, so
    /// the reloaded buffer holds no unsaved change and no external change. The
    /// caller reloads a buffer with unsaved changes only after the user asked
    /// to discard them. See `docs/files.md`.
    pub fn reload(&mut self, text: TextBuffer, identity: Option<FileIdentity>) {
        self.text.advance_replacement(text);
        self.identity = identity;
        self.history_baseline = HistoryBaseline::Current;
        // A large buffer stores its changes from its text at the baseline,
        // and it has no merge base.
        self.recovery_baseline = match (self.identity, self.text.paged_text()) {
            (None, _) => RecoveryBaseline::Missing,
            (Some(identity), Some(paged)) => RecoveryBaseline::large(&identity, paged.index()),
            (Some(_), None) => RecoveryBaseline::saved(&loaded_content(&self.text)),
        };
        let large = self.text.is_large();
        self.recovery_base = (large && self.identity.is_some()).then(|| self.text.snapshot());
        self.external = None;
        self.base = (!large).then(|| self.text.snapshot());
        self.open_conflict = false;
    }

    /// Records the state of the file of a large buffer that only grew.
    ///
    /// The index pass appends the new part to the text, and no piece of the
    /// buffer changes. So the unsaved changes and the undo history stay.
    pub fn follow_growth(&mut self, identity: FileIdentity) {
        self.identity = Some(identity);
        self.external = None;
        if let Some(paged) = self.text.paged_text() {
            // The recovery record names the size of the file that it fits.
            self.recovery_baseline = RecoveryBaseline::large(&identity, paged.index());
        }
    }

    /// Applies one outside change of the file to this clean buffer.
    ///
    /// The change is one undo step, so the generation and the history stay,
    /// and `u` brings back the text before it. `file` is the text of the file,
    /// and it becomes the saved state. See `docs/changes.md`.
    ///
    /// # Errors
    ///
    /// Returns [`EditError`] when the transaction does not fit the text. The
    /// buffer then stays unchanged.
    pub fn follow_file(
        &mut self,
        transaction: Option<EditTransaction>,
        file: &TextBuffer,
        identity: Option<FileIdentity>,
    ) -> Result<(), EditError> {
        debug_assert!(!self.is_modified(), "only a clean buffer follows its file");
        if let Some(transaction) = transaction {
            self.text.apply(transaction)?;
        }
        self.text.adopt_load_state(file);
        self.text.mark_saved();
        self.identity = identity;
        self.history_baseline = HistoryBaseline::Current;
        self.recovery_baseline = self.identity.map_or(RecoveryBaseline::Missing, |_| {
            RecoveryBaseline::saved(&loaded_content(file))
        });
        self.external = None;
        self.base = Some(self.text.snapshot());
        self.open_conflict = false;
        Ok(())
    }

    /// Applies the outside part of one merge to this buffer with unsaved
    /// changes.
    ///
    /// The transaction is one undo step, and the buffer stays modified. `file`
    /// becomes the base text and `identity` the recorded file state, so a save
    /// asks only while a conflict stays open (D-009, D-020). A conflict of the
    /// merge stays open until the next save or reload. See `docs/changes.md`.
    ///
    /// # Errors
    ///
    /// Returns [`EditError`] when the transaction does not fit the text. The
    /// buffer then stays unchanged.
    pub fn merge_file(
        &mut self,
        merge: &ThreeWayMerge,
        file: TextBuffer,
        identity: Option<FileIdentity>,
    ) -> Result<(), EditError> {
        if let Some(transaction) = merge.transaction() {
            self.text.apply(transaction.clone())?;
        }
        self.open_conflict |= !merge.conflicts().is_empty();
        self.recovery_baseline = identity.map_or(RecoveryBaseline::Missing, |_| {
            RecoveryBaseline::saved(&loaded_content(&file))
        });
        self.identity = identity;
        self.base = Some(file);
        // The saved position of the history names the old file, so no
        // position of the history holds the file now.
        self.history_baseline = HistoryBaseline::Invalidated;
        self.external = None;
        Ok(())
    }
}

/// Returns the bytes that the file of a freshly loaded buffer holds.
///
/// A save writes a last line ending that the file can lack, so the recovery
/// baseline must leave out the ending that the load added.
///
/// A loaded text holds no pin, so the read reaches every line.
fn loaded_content(text: &TextBuffer) -> String {
    let mut content = render_content(text).expect("a loaded text holds every line");
    if let Some(ending) = text.added_line_ending() {
        content.truncate(content.len() - ending.as_str().len());
    }
    content
}

/// Returns the short name of one path.
fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The loaded buffers of one editor, keyed by identity.
///
/// The list always holds at least one buffer, so the editor always shows text.
///
/// # Examples
///
/// ```
/// use kvim_workspace::{Buffers, FileBuffer};
///
/// let (mut buffers, scratch) = Buffers::new(FileBuffer::scratch());
/// assert_eq!(buffers.len(), 1);
/// assert_eq!(buffers.get(scratch).map(FileBuffer::name), Some("[Scratch]"));
/// ```
#[derive(Debug)]
pub struct Buffers {
    entries: BTreeMap<BufferId, FileBuffer>,
    next: u32,
}

impl Buffers {
    /// Creates a list that holds one buffer.
    #[must_use]
    pub fn new(first: FileBuffer) -> (Self, BufferId) {
        let id = BufferId(1);
        let mut entries = BTreeMap::new();
        entries.insert(id, first);
        (Self { entries, next: 2 }, id)
    }

    /// Adds one buffer and returns its new identity.
    ///
    /// The list has no bound of its own: the system refuses memory or a file
    /// descriptor before the identities run out. Returns `None` only when the
    /// 32-bit identity counter has issued every identity.
    pub fn insert(&mut self, buffer: FileBuffer) -> Option<BufferId> {
        let id = BufferId(self.next);
        self.next = self.next.checked_add(1)?;
        self.entries.insert(id, buffer);
        Some(id)
    }

    /// Removes one buffer and returns it.
    pub fn remove(&mut self, id: BufferId) -> Option<FileBuffer> {
        self.entries.remove(&id)
    }

    /// Returns the named buffer.
    #[must_use]
    pub fn get(&self, id: BufferId) -> Option<&FileBuffer> {
        self.entries.get(&id)
    }

    /// Returns the named buffer for one change.
    pub fn get_mut(&mut self, id: BufferId) -> Option<&mut FileBuffer> {
        self.entries.get_mut(&id)
    }

    /// Returns the buffer that already owns one path.
    #[must_use]
    pub fn find_target(&self, target: &FileTarget) -> Option<BufferId> {
        self.entries
            .iter()
            .find(|(_, buffer)| buffer.target() == Some(target))
            .map(|(id, _)| *id)
    }

    /// Returns the buffer whose canonical display path matches `path`.
    #[must_use]
    pub fn find_path(&self, path: &Path) -> Option<BufferId> {
        self.entries
            .iter()
            .find(|(_, buffer)| buffer.path() == Some(path))
            .map(|(id, _)| *id)
    }

    /// Retargets every buffer that one workspace mutation moved.
    ///
    /// The call applies the complete list of one mutation, so the paths of the
    /// buffers and the workspace change together.
    pub fn apply_path_updates(&mut self, updates: &[BufferPathUpdate]) {
        for update in updates {
            if let Some(buffer) = self.entries.get_mut(&update.buffer) {
                buffer.set_path(update.path.clone());
            }
        }
    }

    /// Returns the mutation view of every loaded buffer of one root.
    ///
    /// The mutation request holds this list, so the worker validates against
    /// the buffers without reading editor state. A scratch buffer and a buffer
    /// of another worktree root name no contained path of this root, so neither
    /// can block or follow a mutation of it.
    #[must_use]
    pub fn open_buffers(&self, root: &WorktreeRoot) -> Vec<OpenBuffer> {
        self.entries
            .iter()
            .filter_map(|(id, buffer)| {
                let (owner, path) = buffer.target()?.contained()?;
                (&**owner == root).then(|| OpenBuffer {
                    id: *id,
                    path: path.clone(),
                    is_modified: buffer.is_modified(),
                    is_missing: buffer.external_change() == Some(ExternalChange::Missing),
                })
            })
            .collect()
    }

    /// Reports whether any loaded buffer has unsaved changes.
    #[must_use]
    pub fn has_modified_buffer(&self) -> bool {
        self.entries.values().any(FileBuffer::is_modified)
    }

    /// Returns every identity in ascending order.
    #[must_use]
    pub fn ids(&self) -> Vec<BufferId> {
        self.entries.keys().copied().collect()
    }

    /// Returns the number of loaded buffers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Reports whether the list holds no buffer.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
