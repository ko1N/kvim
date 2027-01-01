//! Files, buffers, atomic save, the file tree, workspace mutations, and pickers.
//!
//! The crate owns buffer identity, the loaded buffer list, file loading, the
//! staged atomic save, external-change detection, the persistent undo file, the
//! file tree, the file-operation clipboard, the workspace mutations, and the
//! picker framework.
//!
//! With the `services` feature, every blocking step lives in `FileRequest::run`
//! and `WorkspaceRequest::run`. The terminal event loop builds one request,
//! hands it to the bounded worker service, and applies the returned `FileResult`
//! or `WorkspaceResult` as one state transition. No function of this crate
//! reads or writes visible editor state. See `docs/files.md` and
//! `docs/responsiveness.md`.
//!
#![cfg_attr(test, allow(clippy::absolute_paths))]

#[cfg(feature = "services")]
mod buffer;
#[cfg(feature = "services")]
mod clipboard;
#[cfg(feature = "services")]
mod durable;
#[cfg(feature = "services")]
mod file;
#[cfg(feature = "services")]
mod git;
#[cfg(feature = "services")]
mod git_committed;
#[cfg(feature = "services")]
mod git_filter;
#[cfg(feature = "services")]
mod git_submodule;
#[cfg(feature = "services")]
mod hash;
#[cfg(feature = "services")]
mod identity;
#[cfg(feature = "services")]
mod mutation;
#[cfg(feature = "services")]
mod open;
#[cfg(feature = "services")]
mod paged;
#[cfg(feature = "services")]
mod picker;
#[cfg(feature = "services")]
mod picker_request;
#[cfg(feature = "services")]
mod recovery;
#[cfg(feature = "services")]
mod request;
#[cfg(feature = "services")]
mod ripgrep;
#[cfg(feature = "services")]
mod tree;
#[cfg(feature = "services")]
mod tree_request;
#[cfg(feature = "services")]
mod undo_file;
#[cfg(feature = "services")]
mod walk;

#[cfg(all(feature = "services", any(test, feature = "test-support")))]
pub mod temp;
#[cfg(all(test, feature = "services"))]
mod tests;

#[cfg(all(test, feature = "services"))]
mod sim_tests;

#[cfg(feature = "services")]
pub use buffer::{
    BufferId, Buffers, ExternalChange, FileBuffer, SCRATCH_BUFFER_NAME, SaveApplyOutcome,
};
#[cfg(feature = "services")]
pub use clipboard::FileClipboard;
#[cfg(feature = "services")]
pub use durable::{DurableOutcome, Indeterminate, RecoveryAction, RecoveryFailure};
#[cfg(feature = "services")]
mod named;
#[cfg(feature = "services")]
pub use file::{
    FileChange, FileIdentity, FileNode, FileTarget, LoadProgress, LoadRefusal, LoadedFile,
    OpenError, SaveError, SaveIntent, SavedFile, WriteEnd, WriteNotice, load, load_named,
    load_named_reporting, load_reporting, render_content,
};
#[cfg(feature = "services")]
pub use named::NamedPathError;
// The workspace crate uses the domain-neutral selector for picker ranking. It
// does not re-export the lower-level fuzzy API. See `docs/files.md`.
#[cfg(feature = "services")]
pub use git::{
    GIT_PREFIX_OUTPUT_BYTES_MAX, GIT_PROGRAM, GitExecutionPolicy, GitStatus, GitStatusFailure,
    GitStatusRead, GitStatusRequest, GitStatusSnapshot, GitUnavailable,
};
#[cfg(feature = "services")]
pub use git_committed::{CommittedText, CommittedTextRequest, GitHead};
#[cfg(feature = "services")]
pub use mutation::{
    BufferPathUpdate, FileOperation, MutationError, MutationOutcome, MutationPlan, NamedEntry,
    OpenBuffer, Overwrite, ReplacedBuffer, TakenDestination, TransferMode,
};
#[cfg(feature = "services")]
pub use paged::{
    INDEX_BATCH_PAGES, IndexBatch, IndexChunk, IndexEnd, IndexOutcome, IndexRequest, LargeChange,
    LargeCheck, LargeFile, LargeSave, LargeSaved, PAGE_CACHE_BYTES, PAGE_INDEX_VERSION,
    PageReadError, PageRequest, PageResult, PageWant, PagedFile, ResidentPages, WorkerPages,
    page_checksum, page_index_path, read_page_index, write_page_index,
};
#[cfg(feature = "services")]
pub use picker::{
    Acceptance, Candidate, CandidateTarget, PICKER_MATCH_CHARS_MAX, Picker, PickerKind,
    PreviewTarget,
};
#[cfg(feature = "services")]
pub use picker_request::{
    PREVIEW_CONTEXT_LINES, PREVIEW_LINE_CHARS_MAX, PickerRequest, PickerResult, PickerSlot,
    Preview, PreviewError, PreviewKey, SearchStream, read_preview,
};
#[cfg(feature = "services")]
pub use recovery::{
    LargeReplay, Protection, RECOVERY_NAMES_MAX, RECOVERY_RECORD_VERSION, RecoveredChange,
    RecoveryBaseline, RecoveryError, RecoveryHandle, RecoveryRecord, RecoveryRefusal, RecoveryScan,
    RecoveryText, UndecidedRecord, delete_recovery_record, read_recovery_record,
    recovery_record_path, replay_large_changes, write_recovery_record,
};
#[cfg(feature = "services")]
pub use request::{
    FilePath, FileRequest, FileResult, MergedChange, OpenRequest, OpenedFile, OpenedRecovery,
    OutsideChange, RecoveryLookup, ReloadOutcome, ReloadRequest, ReloadTarget, ReloadTrigger,
    ReloadedBuffer, SaveAsRequest, SaveRequest, SavedBuffer,
};
#[cfg(feature = "services")]
pub use ripgrep::{
    MatchStream, ParsedMatches, RIPGREP_COLUMNS_MAX, RIPGREP_PART_BYTES, RIPGREP_PROGRAM,
    ripgrep_command,
};
#[cfg(feature = "services")]
pub use tree::{
    DirectoryIdentity, DirectoryListing, EntryKind, Expansion, FileTree, HIDDEN_NAMES,
    HiddenPolicy, LinkKind, NameMatch, Notice, ReadError, RowContent, TreeEntry, TreeRow,
    Truncation, read_directory,
};
#[cfg(feature = "services")]
pub use tree_request::{MutateRequest, WorkspaceRequest, WorkspaceResult};
#[cfg(feature = "services")]
pub use undo_file::{
    UNDO_FILE_VERSION, UndoFileError, UndoRecord, page_index_hash, read_record,
    restore_large_record, undo_file_path, write_large_record, write_record,
};
#[cfg(feature = "services")]
pub use walk::{IGNORE_FILE_BYTES_MAX, WalkOutcome, walk_files};
