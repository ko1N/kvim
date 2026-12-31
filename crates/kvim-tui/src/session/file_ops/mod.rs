//! The file operations of the session: the one operation that runs, the
//! operations that wait for it, and the result that the worker returns.
//!
//! A file command builds one request and puts it in the outbox. The event loop
//! hands it to the worker and returns the typed result here. `save.rs`,
//! `reload.rs`, and `open.rs` hold the commands. See `docs/files.md`.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use kvim_core::BufferRevision;
use kvim_ui::WindowId;
use kvim_workspace::{BufferId, FilePath, FileRequest, Overwrite, SaveIntent, WriteNotice};

use crate::embed::EventReservation;
use crate::language::{AfterSave, PendingPosition};
use crate::session::close::LastBuffer;
use crate::session::file_ops::activity::FileActivity;
use crate::session::file_ops::open::FileReach;
use crate::session::file_ops::reload::{PendingReload, ReloadOrigin};
use crate::session::file_ops::save::{FormatBeforeSave, SaveAllRun, SaveGoal, SaveStep};
use crate::session::types::file_name_of;
use crate::session::waiting::{SaveWait, UnconfirmedWrite};
use crate::session::{RunEnd, UnsavedChanges, tree_change};
use crate::source_change_emphasis::SourceChangeEmphasis;
use crate::source_presentation::SourcePresentation;
use crate::tree::TreeChange;

/// The state of the file operations of one session.
#[derive(Debug, Default)]
pub(super) struct FileOps {
    /// The one file operation, from its queued request to its slot.
    pub(in crate::session) activity: FileActivity,
    /// The user file operations that wait for the running one.
    ///
    /// A value exists only while something blocks it, because every end of a
    /// file operation and of a format starts the waiting operations.
    pub(in crate::session) waiting: Waiting,
    /// Reports whether a workspace change still needs its reload check.
    ///
    /// The editor runs one file operation at a time, so a burst that arrives
    /// during a save waits for that save instead of displacing it.
    pub(in crate::session) reload_due: bool,
    /// The buffers whose unsaved changes `:q!` discarded and whose files the
    /// editor still has to read, each with the revision that the user discarded.
    /// The list holds one entry for each loaded buffer at most.
    pub(in crate::session) discards: BTreeMap<BufferId, BufferRevision>,
    /// The file that the running open or reload names.
    pub(in crate::session) subject: String,
    /// The saves without a confirmed outcome when the editor ended.
    pub(in crate::session) unconfirmed: Vec<UnconfirmedWrite>,
    /// The paths that the editor opens.
    pub(in crate::session) reach: FileReach,
}

/// The file operation that the editor waits for.
///
/// The editor runs one file operation at a time, so a second request cannot
/// apply an obsolete result over a newer buffer state.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum PendingFile {
    /// One change of the file tree runs. It is a file operation too, so no save
    /// runs beside it.
    TreeChange {
        kind: tree_change::ChangeKind,
        /// The name of the first entry that the change acts on.
        name: String,
        /// The first named entry, as the report of the editor's end names it.
        path: PathBuf,
        /// What the worker tells an editor that ended before the result.
        notice: WriteNotice,
        /// Whether input still waits for the change.
        wait: SaveWait,
    },
    /// One ordinary file is loading.
    Open {
        /// The editor window that asked, which shows the file.
        window: WindowId,
        /// The cursor target inside the file, for a jump. A failed open drops
        /// it together with the request.
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup file is loading beside its construction scratch.
    InitialOpen {
        scratch: BufferId,
        revision: BufferRevision,
    },
    /// One file is loading for atomic source-change emphasis.
    SourceChangeOpen {
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One loaded clean file is refreshing for atomic source-change emphasis.
    SourceChangeReload {
        target: PendingReload,
        emphasis: SourceChangeEmphasis,
        generation: u64,
    },
    /// One file is loading for an atomic source presentation.
    SourcePresentation(SourcePresentation),
    /// One buffer is saving.
    Save {
        /// The buffer that the save belongs to.
        buffer: BufferId,
        /// The step that follows the save.
        then: AfterSave,
        /// The format state that the save report names.
        format: FormatBeforeSave,
        /// The write of every modified buffer that this save belongs to.
        run: Option<SaveAllRun>,
        /// What the save writes.
        goal: SaveGoal,
        /// Whether the step after the save still follows it.
        wait: SaveWait,
        /// What the worker reports about the write.
        notice: WriteNotice,
        /// The buffer revision that the write holds.
        revision: BufferRevision,
    },
    /// Loaded buffers are checked against their files.
    Reload {
        /// The buffers that the result may replace, bounded by the buffer list.
        targets: Vec<PendingReload>,
        /// Who asked for the check.
        origin: ReloadOrigin,
    },
}

/// The most writes that can wait when one more closing save arrives.
///
/// The bound follows from the structure: one write of a plain command, and one
/// write of a closing save that `Ctrl-C` released. A further closing save is
/// refused. A write of every modified buffer keeps the writes to a named path,
/// of which these two sources make at most two.
pub(super) const WAITING_WRITES_MAX: usize = 2;

/// The file operations of the user that wait for the running file operation.
///
/// A closing save also waits for the format of an earlier save. The writes run
/// first, in their order, and then the one operation that input waits for.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Waiting {
    /// The writes that input does not wait for, unless one of them quits.
    pub(in crate::session) writes: VecDeque<WaitingWrite>,
    /// The operation that input waits for.
    pub(in crate::session) blocking: Option<BlockingFile>,
}

impl Waiting {
    /// Reports whether the editor quits after one of the writes.
    pub(in crate::session) fn write_quits(&self) -> bool {
        self.writes.iter().any(WaitingWrite::quits)
    }
}

/// One write that waits and that input does not wait for.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum WaitingWrite {
    /// The save of one buffer, which keeps its window.
    Buffer {
        buffer: BufferId,
        step: SaveStep,
        run: Option<SaveAllRun>,
    },
    /// The write of every modified buffer.
    All { intent: SaveIntent, end: RunEnd },
}

impl WaitingWrite {
    /// Reports whether the editor quits after this write.
    pub(super) fn quits(&self) -> bool {
        matches!(
            self,
            Self::All {
                end: RunEnd::Quit,
                ..
            } | Self::Buffer {
                run: Some(SaveAllRun {
                    end: RunEnd::Quit,
                    ..
                }),
                ..
            }
        )
    }
}

/// One operation that waits for a file operation or a save, and that input
/// waits for (D-017).
#[derive(Debug, Eq, PartialEq)]
pub(super) enum BlockingFile {
    /// One file opens.
    Open { path: FilePath, target: OpenTarget },
    /// One buffer reads its file again.
    Reload {
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// One window closes, as `:q`, `:q!`, and the window close key ask.
    CloseWindow {
        region: WindowId,
        buffer: BufferId,
        unsaved: UnsavedChanges,
    },
    /// The editor ends, as `:qa` and `:qa!` ask.
    QuitAll { unsaved: UnsavedChanges },
    /// One buffer leaves the buffer list.
    RemoveBuffer { buffer: BufferId, last: LastBuffer },
    /// One change of the file tree.
    TreeChange {
        change: TreeChange,
        overwrite: Overwrite,
    },
    /// One save that closes a window after it completes.
    CloseSave {
        buffer: BufferId,
        window: WindowId,
        step: SaveStep,
    },
}

/// Where the file of one ordinary open goes.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum OpenTarget {
    /// The window that asked, with the cursor target of a jump.
    Window {
        window: WindowId,
        position: Option<PendingPosition>,
        /// The path as the user typed it, which the message of a failed open
        /// shows. `None` for a path that no user typed.
        typed: Option<PathBuf>,
    },
    /// The standalone startup, which replaces its unchanged scratch buffer.
    Startup {
        scratch: BufferId,
        revision: BufferRevision,
    },
}

impl FileOps {
    /// Takes the file request that the event loop must submit.
    pub(in crate::session) fn take_request(&mut self) -> Option<FileRequest> {
        self.activity.take_request()
    }

    /// Takes the pending operation and the event slot of the running one.
    pub(in crate::session) fn abandon(
        &mut self,
    ) -> (Option<PendingFile>, Option<EventReservation>) {
        let pending = self.activity.take_pending();
        let slot = self.activity.take_slot();
        (pending, slot)
    }

    /// Reports whether a write already waits.
    pub(in crate::session) fn write_waits(&self) -> bool {
        !self.waiting.writes.is_empty()
    }

    /// Holds one write until the running file operation ends.
    ///
    /// A write of every modified buffer covers each waiting write of an own
    /// file, so it replaces those. A write to a named path stays. The callers
    /// refuse a second plain write of one buffer.
    pub(in crate::session) fn wait_write(&mut self, write: WaitingWrite) {
        if matches!(write, WaitingWrite::All { .. }) {
            self.waiting.writes.retain(|waiting| {
                matches!(
                    waiting,
                    WaitingWrite::Buffer {
                        step: SaveStep::Write(_, SaveGoal::Path { .. }),
                        ..
                    }
                )
            });
        }
        self.waiting.writes.push_back(write);
    }

    /// Holds one operation until nothing blocks it, and reports whether it
    /// waits.
    ///
    /// Input waits while it waits, so only an open that no key asks for, such
    /// as a late definition answer, can find another one. It is refused.
    pub(in crate::session) fn wait_blocking(&mut self, operation: BlockingFile) -> bool {
        // `Ctrl-C` keeps the write of a closing save, so the writes need room.
        let no_room = matches!(operation, BlockingFile::CloseSave { .. })
            && self.waiting.writes.len() >= WAITING_WRITES_MAX;
        if self.waiting.blocking.is_some() || no_room {
            return false;
        }
        self.waiting.blocking = Some(operation);
        true
    }

    /// Takes the next waiting operation, once nothing blocks it.
    ///
    /// `asks` tells that a save asks about a changed file, and `format_runs`
    /// that the format of an earlier save runs. The write of every modified
    /// buffer queues its next save before this call, so it finishes completely
    /// first.
    pub(in crate::session) fn next_waiting(
        &mut self,
        asks: bool,
        format_runs: bool,
    ) -> NextWaiting {
        let needs_format_slot = match self.waiting.writes.front() {
            Some(WaitingWrite::Buffer {
                step: SaveStep::Format(_),
                ..
            }) => true,
            Some(_) => false,
            None => matches!(
                self.waiting.blocking,
                Some(BlockingFile::CloseSave { .. } | BlockingFile::TreeChange { .. })
            ),
        };
        // A save that asks about a changed file is not finished.
        if asks || self.activity.is_busy() || (needs_format_slot && format_runs) {
            return NextWaiting::Nothing;
        }
        if let Some(write) = self.waiting.writes.pop_front() {
            return NextWaiting::Write(write);
        }
        match self.waiting.blocking.take() {
            Some(operation) => NextWaiting::Blocking(operation),
            None => NextWaiting::Nothing,
        }
    }

    /// Puts one file request in the outbox for the event loop.
    pub(in crate::session) fn queue(&mut self, request: FileRequest, pending: PendingFile) {
        debug_assert!(
            !self.activity.is_busy(),
            "the editor runs one file operation at a time"
        );
        debug_assert!(
            !self.activity.is_queued(),
            "the event loop takes the queued request before the next command runs"
        );
        self.subject = match &request {
            FileRequest::Open(open) => file_name_of(open.path.as_path()),
            FileRequest::Reload(reload) => reload
                .targets
                .first()
                .map_or_else(String::new, |first| file_name_of(first.target.as_path())),
            FileRequest::Save(_) | FileRequest::SaveAs(_) => String::new(),
        };
        self.activity.queue(request, pending);
    }
}

/// What the waiting operations start next.
#[derive(Debug)]
pub(super) enum NextWaiting {
    /// Nothing waits, or something blocks it.
    Nothing,
    /// One write starts.
    Write(WaitingWrite),
    /// The operation that input waits for starts.
    Blocking(BlockingFile),
}

/// The refusal of an operation that cannot wait behind the running one.
pub(super) const FILE_OPERATION_RUNNING_NOTE: &str = "one file operation is already running";
pub(in crate::session) mod activity;
pub(in crate::session) mod open;
pub(in crate::session) mod quit;
pub(in crate::session) mod reload;
pub(in crate::session) mod save;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
