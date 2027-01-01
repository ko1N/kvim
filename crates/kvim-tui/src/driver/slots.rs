//! The publication slots of the main lane of the editor driver.
//!
//! One slot holds the one running request of its kind. A newer request in a
//! slot cancels the older one, and the gate rejects the obsolete result. See
//! `docs/responsiveness.md`.

use kvim_runtime::RequestSlot;

/// The publication slot of every file operation.
///
/// The editor runs one file operation at a time, so one slot holds every open
/// and every save. A newer request cancels the older request in this slot.
pub(super) const FILE_SLOT: RequestSlot = RequestSlot::new(1);

/// The publication slot of every buffer analysis.
///
/// One slot holds the analysis of the active buffer, so a newer buffer version
/// cancels the parse of the version that it replaced.
pub(super) const ANALYSIS_SLOT: RequestSlot = RequestSlot::new(2);

/// The publication slot of every workspace operation.
///
/// The file tree runs one directory read or one mutation at a time, so one slot
/// holds every workspace operation.
pub(super) const WORKSPACE_SLOT: RequestSlot = RequestSlot::new(3);

/// The publication slot of the candidates of the open picker.
///
/// A newer query cancels the search that it replaces, so the obsolete `rg`
/// process stops and its result never reaches the screen.
pub(super) const PICKER_SLOT: RequestSlot = RequestSlot::new(4);

/// The publication slot of the preview of the open picker.
///
/// A newer selection cancels the preview that it replaces.
pub(super) const PREVIEW_SLOT: RequestSlot = RequestSlot::new(5);

/// The publication slot of every system clipboard command.
///
/// The session runs one clipboard operation at a time, so one slot holds every
/// write and every read. A newer operation cancels the command that it
/// replaces. See `docs/clipboard.md`.
pub(super) const CLIPBOARD_SLOT: RequestSlot = RequestSlot::new(6);

/// The publication slot of the Git status of the workspace.
///
/// The file tree runs one status read at a time. A newer trigger waits for the
/// read that runs and starts its own read after it. See `docs/git.md`.
pub(super) const GIT_SLOT: RequestSlot = RequestSlot::new(7);

/// The publication slot of the external formatter of one buffer.
///
/// A save waits for its formatter answer, and the session starts no second
/// format while one runs, so one slot holds every formatter run. See `docs/language-services.md`.
pub(super) const FORMAT_SLOT: RequestSlot = RequestSlot::new(8);

/// The publication slot of the workspace walk of the command-line completion.
///
/// One open command line asks for one walk, so a newer command line cancels the
/// walk of the line that it replaces and the gate rejects the obsolete result.
/// See `docs/files.md`.
pub(super) const COMPLETION_SLOT: RequestSlot = RequestSlot::new(9);

/// The publication slot of the rank of the walked files for one completion key.
///
/// A newer key cancels the older rank, and the gate rejects its answer.
pub(super) const COMPLETION_RANK_SLOT: RequestSlot = RequestSlot::new(13);

/// The publication slot of the host probe of the `:diagnostics` command.
///
/// One command starts one probe, and the session starts no second probe while
/// one runs, so one slot holds every host report. See `docs/architecture.md`.
pub(super) const DIAGNOSTICS_SLOT: RequestSlot = RequestSlot::new(10);

/// The publication slots of the commit marks: the read of one committed text
/// and the difference of one buffer revision. The session starts one job of
/// each kind at a time (`docs/changes.md`).
pub(super) const COMMIT_TEXT_SLOT: RequestSlot = RequestSlot::new(11);
pub(super) const COMMIT_DIFFERENCE_SLOT: RequestSlot = RequestSlot::new(12);

/// The publication slot of the command that a worker runs over text that is
/// not resident.
///
/// Later input waits while such a command runs, so one slot holds every far
/// command. `Ctrl-C` cancels the slot. See `docs/large-files.md`.
pub(super) const FAR_COMMAND_SLOT: RequestSlot = RequestSlot::new(14);
