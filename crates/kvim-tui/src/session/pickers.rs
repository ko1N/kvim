//! The pickers of the session and the workspace walk of the path completion.
//!
//! A picker and a path completion both read the workspace off the event loop.
//! The session builds the request here and rejects an obsolete result. See
//! `docs/responsiveness.md`.

use std::mem;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::Arc;

use kvim_input::{Command, CommandLineCommand, PromptKind};
use kvim_language::DocumentPosition;
use kvim_ui::ListItem;
use kvim_workspace::{
    Acceptance, Candidate, PickerKind, PickerRequest, PickerResult, PickerSlot as RequestSlot,
};

use super::types::Redraw;
use super::{MessageLevel, Session};
use crate::language::PendingPosition;
use crate::picker::{PickerFailure, PickerState, RIPGREP_MISSING_NOTE, picker_areas};
use crate::tree::home_label;

/// The workspace walk that completes the path argument of one command line.
///
/// The state records whether the open command line already asked for its walk,
/// so a later character of the same line asks for no second walk. A line that
/// holds no path argument asks for nothing, and a closed line returns to
/// [`CompletionWalk::Unasked`]. See `docs/files.md`.
pub(super) enum CompletionWalk {
    /// The line asked for no walk, because it holds no path argument.
    Unasked,
    /// A host-owned line owns the walk and its facade request identity.
    HostQueued {
        session: u64,
        request: u64,
        line: String,
        work: PickerRequest,
    },
    /// A host-owned walk runs or has finished.
    HostTaken {
        session: u64,
        request: u64,
        line: String,
        files: Option<Vec<Candidate>>,
    },
    /// The line asked for the walk, and the request waits for the event loop.
    Queued(PickerRequest),
    /// The event loop took the request of the line.
    ///
    /// The files stay empty while the walk runs, and after a cancelled or timed
    /// out walk, so the completion then offers no path and the command line
    /// stays usable.
    Taken(Vec<Candidate>),
}

impl CompletionWalk {
    /// Returns the workspace files that the finished walk collected.
    pub(super) fn files(&self) -> &[Candidate] {
        match self {
            Self::Unasked | Self::Queued(_) | Self::HostQueued { .. } => &[],
            Self::Taken(files) => files,
            Self::HostTaken { files, .. } => files.as_deref().unwrap_or(&[]),
        }
    }

    /// Takes the queued request and records that the line asked for its walk.
    ///
    /// The recorded state outlives the request, so the next character of the
    /// same line queues no second walk.
    fn take_request(&mut self) -> Option<PickerRequest> {
        match mem::replace(self, Self::Taken(Vec::new())) {
            Self::Queued(request) => Some(request),
            Self::HostQueued {
                session,
                request,
                line,
                work,
            } => {
                *self = Self::HostTaken {
                    session,
                    request,
                    line,
                    files: None,
                };
                Some(work)
            }
            // The line asked for no walk, or the event loop already took the
            // request, so the state stays as it was.
            unchanged @ (Self::Unasked | Self::Taken(_) | Self::HostTaken { .. }) => {
                *self = unchanged;
                None
            }
        }
    }
}

/// The picker that covers the terminal, while one is open.
///
/// The picker owns its own prompt, so it lives exactly as long as that
/// prompt. See `docs/files.md`.
#[derive(Default)]
pub(super) struct PickerSlot {
    /// The open picker.
    pub(super) open: Option<PickerState>,
    /// Reports whether the editor already named the missing `rg` command.
    ///
    /// A missing command is a normal state, so the editor reports it once and
    /// stays usable.
    pub(super) ripgrep_reported: bool,
}

impl Session {
    /// Opens one picker over the complete terminal.
    ///
    /// The picker reads its query through the prompt of the message line, which
    /// its own overlay shows, so the editor opens no second input mechanism.
    /// The buffer picker receives its candidates at once, and the other two ask
    /// the bounded services for theirs. See `docs/files.md`.
    pub(super) fn open_picker(&mut self, kind: PickerKind) -> Redraw {
        let root = Arc::clone(&self.env.root);
        let buffers = match kind {
            PickerKind::Buffers => self.buffer_candidates(),
            PickerKind::Files | PickerKind::Search => Vec::new(),
        };
        let mut picker = PickerState::open(kind, root, buffers);
        picker.set_preview_rows(usize::from(self.env.area.height));
        self.picker.open = Some(picker);
        self.open_prompt(PromptKind::Picker)
    }

    /// Returns one candidate for every loaded buffer.
    fn buffer_candidates(&self) -> Vec<Candidate> {
        let root = self.sidebar.tree.tree().root();
        self.buffers
            .ids()
            .into_iter()
            .filter_map(|id| {
                let file = self.buffers.get(id)?;
                // A path outside the root shows as the window bar shows it.
                let path = file.target().map(|target| match target.contained() {
                    Some(_) => target.as_path().to_path_buf(),
                    None => PathBuf::from(home_label(target.as_path(), self.sidebar.tree.home())),
                });
                Some(Candidate::buffer(root, id, path.as_deref(), file.name()))
            })
            .collect()
    }

    /// Applies one semantic command while a picker owns the keys.
    pub(super) fn apply_picker_command(&mut self, command: Command) -> Redraw {
        // The picker holds no terminal size, so the half-page step reads the
        // visible result rows from the layout, as the scroll path does.
        let rows_visible = usize::from(picker_areas(self.env.area).results.height);
        let Some(picker) = self.picker.open.as_mut() else {
            debug_assert!(false, "the caller checked that one picker is open");
            return Redraw::Skipped;
        };
        match command {
            Command::PickerSelectNext => picker.select_next(),
            Command::PickerSelectPrevious => picker.select_previous(),
            Command::PickerSelectPageNext => picker.select_page_next(rows_visible),
            Command::PickerSelectPagePrevious => picker.select_page_previous(rows_visible),
            // The picker table holds no other command.
            _ => return Redraw::Skipped,
        }
        Redraw::Needed
    }

    /// Opens the accepted row and closes the picker.
    ///
    /// A row that names a file opens it at the matched line. A row that names a
    /// loaded buffer needs no file read at all.
    pub(super) fn accept_picker(&mut self, picker: Option<&PickerState>) -> Redraw {
        let Some(acceptance) = picker.and_then(PickerState::accept) else {
            // An empty result list accepts nothing, and the closed picker
            // restores the previous view.
            return Redraw::Needed;
        };
        // The accepted row moves the cursor, and it can also change the buffer
        // of the focused window, so the position under the picker joins the
        // list before either move.
        self.record_jump();
        // A picker that opened over the file sidebar gives the keys to the
        // chosen file, as a picker of Neovim does.
        let window = self.windows.focused_window();
        self.windows.focus_region(window);
        self.sync_context();
        match acceptance {
            Acceptance::ShowBuffer { buffer } => self.switch_to(buffer).or(Redraw::Needed),
            Acceptance::OpenFile {
                path,
                line,
                byte_column,
            } => {
                let position = DocumentPosition::new(
                    u32::try_from(line).unwrap_or(u32::MAX),
                    u32::try_from(byte_column).unwrap_or(0),
                );
                self.open_at(path, PendingPosition::Document(position))
                    .or(Redraw::Needed)
            }
        }
    }

    /// Moves the query of the open picker to the text of its prompt.
    pub(super) fn sync_picker_query(&mut self) {
        let query = self
            .prompt
            .line
            .as_ref()
            .filter(|prompt| prompt.kind == PromptKind::Picker)
            .map(|prompt| prompt.line.text().to_owned());
        let (Some(query), Some(picker)) = (query, self.picker.open.as_mut()) else {
            return;
        };
        picker.set_query(&query);
    }

    /// Asks for the workspace walk when the line first holds a path argument.
    ///
    /// Most command lines take no path, so `:w`, `:q`, and a line number ask
    /// for no walk of the workspace at all. The parser owns the rule that names
    /// the command that takes a path, so the parser and the completion can
    /// never disagree about it.
    ///
    /// The state of the walk records the request of the line, so every later
    /// character of that line asks for no second walk. See `docs/files.md`.
    pub(super) fn sync_completion_walk(&mut self) {
        if !matches!(self.prompt.walk, CompletionWalk::Unasked) {
            return;
        }
        let takes_path = self.prompt.line.as_ref().is_some_and(|prompt| {
            prompt.kind == PromptKind::CommandLine
                && CommandLineCommand::path_argument(prompt.line.text()).is_some()
        });
        if !takes_path {
            return;
        }
        self.prompt.walk = CompletionWalk::Queued(PickerRequest::Files {
            root: Arc::clone(&self.env.root),
        });
    }

    /// Takes the picker request that the event loop must submit.
    ///
    /// The session never walks the workspace, never runs `rg`, and never reads
    /// a preview, so the event loop hands the request to the bounded worker or
    /// process service. See `docs/responsiveness.md`.
    pub fn take_picker_request(&mut self) -> Option<PickerRequest> {
        self.picker.open.as_mut()?.take_request()
    }

    /// Applies one completed picker operation as one state transition.
    ///
    /// A result that reaches no open picker changes nothing, because the reader
    /// already closed the overlay that asked for it.
    #[must_use]
    pub fn apply_picker_result(&mut self, result: PickerResult) -> Redraw {
        let Some(picker) = self.picker.open.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.apply_result(result);
        self.reconcile_picker();
        redraw
    }

    /// Takes the workspace walk that the open command line asked for.
    ///
    /// The session walks no directory, so the event loop hands the request to
    /// the bounded worker service. The command line keeps every key while the
    /// walk runs. See `docs/responsiveness.md`.
    pub fn take_completion_request(&mut self) -> Option<PickerRequest> {
        self.prompt.walk.take_request()
    }

    /// Applies the finished workspace walk of the command-line completion.
    ///
    /// The list opens on the next completion key, so the result changes no
    /// visible state and requests no frame.
    ///
    /// A result that reaches a closed command line changes nothing, because the
    /// user already left the line that asked for it. A line that asked for no
    /// walk holds no result either.
    #[must_use]
    pub fn apply_completion_result(&mut self, result: PickerResult) -> Redraw {
        let PickerResult::Candidates { candidates, .. } = result else {
            debug_assert!(
                false,
                "the command line asks for one workspace walk and for no preview"
            );
            return Redraw::Skipped;
        };
        if let CompletionWalk::HostTaken { files, .. } = &mut self.prompt.walk {
            *files = Some(candidates);
            return Redraw::Skipped;
        }
        // A host request that waits for a free worker replaces the walk that
        // still runs, so the result of that older walk meets a queued request
        // and changes nothing.
        debug_assert!(
            self.prompt.line.is_some()
                || matches!(
                    self.prompt.walk,
                    CompletionWalk::Unasked | CompletionWalk::HostQueued { .. }
                ),
            "the closed prompt drops the walk of the line that asked for it"
        );
        let CompletionWalk::Taken(files) = &mut self.prompt.walk else {
            return Redraw::Skipped;
        };
        *files = candidates;
        Redraw::Skipped
    }

    /// Reports that one picker request produced no result.
    ///
    /// A missing external command is a normal state. The editor names it once
    /// and stays fully usable without the search picker.
    #[must_use]
    pub fn abandon_picker_request(&mut self, slot: RequestSlot, failure: PickerFailure) -> Redraw {
        let Some(picker) = self.picker.open.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.abandon(slot, failure);
        if failure == PickerFailure::CommandMissing && !self.picker.ripgrep_reported {
            self.picker.ripgrep_reported = true;
            self.set_message(RIPGREP_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        redraw
    }

    /// Moves the visible result rows so the selected row stays visible.
    pub(super) fn reconcile_picker(&mut self) {
        let rows = usize::from(picker_areas(self.env.area).results.height);
        if let Some(picker) = self.picker.open.as_mut() {
            picker.reconcile(rows);
        }
    }

    /// Reconciles the completion viewport after selection, data, or geometry changes.
    pub(super) fn reconcile_completion(&mut self) {
        let Some(layout) = self.completion_layout() else {
            return;
        };
        let Some(prompt) = self.prompt.line.as_mut() else {
            debug_assert!(false, "the completion layout belongs to an open prompt");
            return;
        };
        let Some(completion) = prompt.completion.as_ref() else {
            debug_assert!(false, "the completion layout belongs to an open completion");
            return;
        };
        prompt
            .completion_viewport
            .set_height_rows(u16::try_from(layout.shown).unwrap_or(u16::MAX));
        prompt.completion_viewport.reconcile(
            completion
                .candidates()
                .iter()
                .map(|_| ListItem::new(NonZeroU16::MIN)),
            Some(completion.selected_row()),
        );
    }
}

#[cfg(test)]
#[path = "pickers_tests.rs"]
mod tests;
