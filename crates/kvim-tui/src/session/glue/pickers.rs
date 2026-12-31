//! The `impl Session` part of the pickers: the host entry points, the buffer
//! candidates, and the route of an accepted row.

use std::path::PathBuf;

use kvim_input::PromptKind;
use kvim_language::DocumentPosition;
use kvim_runtime::PartDemand;
use kvim_workspace::PickerSlot as RequestSlot;
use kvim_workspace::{Acceptance, Candidate, PickerKind, PickerRequest, PickerResult};

use crate::language::PendingPosition;
use crate::picker::{PickerFailure, PickerState};
use crate::session::Session;
use crate::session::types::Redraw;
use crate::tree::home_label;

impl Session {
    /// Opens one picker over the complete terminal.
    ///
    /// The picker reads its query through the prompt of the message line, which
    /// its own overlay shows, so the editor opens no second input mechanism.
    /// The buffer picker receives its candidates at once, and the other two ask
    /// the bounded services for theirs. See `docs/files.md`.
    pub(in crate::session) fn open_picker(&mut self, kind: PickerKind) -> Redraw {
        let buffers = match kind {
            PickerKind::Buffers => self.buffer_candidates(),
            PickerKind::Changes => self.change_candidates(),
            PickerKind::Files | PickerKind::Search => Vec::new(),
        };
        self.picker.open(kind, buffers, &self.env);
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

    /// Opens the accepted row and closes the picker.
    ///
    /// A row that names a file opens it at the matched line. A row that names a
    /// loaded buffer needs no file read at all.
    pub(in crate::session) fn accept_picker(&mut self, picker: Option<&PickerState>) -> Redraw {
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
    pub(in crate::session) fn sync_picker_query(&mut self) {
        let query = self
            .prompt
            .line
            .as_ref()
            .filter(|prompt| prompt.kind == PromptKind::Picker)
            .map(|prompt| prompt.line.text().to_owned());
        self.picker.sync_query(query.as_deref());
    }

    /// Takes the picker request that the event loop must submit.
    ///
    /// The session never walks the workspace, never runs `rg`, and never reads
    /// a preview, so the event loop hands the request to the bounded worker or
    /// process service. See `docs/responsiveness.md`.
    pub fn take_picker_request(&mut self) -> Option<PickerRequest> {
        self.picker.take_request()
    }

    /// Gives the open picker the demand of the search that the event loop
    /// started, so the picker asks for rows while the user scrolls.
    pub fn attach_search_demand(&mut self, demand: PartDemand) {
        self.picker.attach_search(demand);
    }

    /// Applies one completed picker operation as one state transition.
    ///
    /// A result that reaches no open picker changes nothing, because the reader
    /// already closed the overlay that asked for it.
    #[must_use]
    pub fn apply_picker_result(&mut self, result: PickerResult) -> Redraw {
        self.picker.apply_result(result, &self.env)
    }

    /// Reports that one picker request produced no result.
    ///
    /// A missing external command is a normal state. The editor names it once
    /// and stays fully usable without the search picker.
    #[must_use]
    pub fn abandon_picker_request(&mut self, slot: RequestSlot, failure: PickerFailure) -> Redraw {
        self.picker.abandon(slot, failure, &mut self.out)
    }

    /// Moves the visible result rows so the selected row stays visible.
    pub(in crate::session) fn reconcile_picker(&mut self) {
        self.picker.reconcile(&self.env);
    }
}

#[cfg(test)]
#[path = "pickers_tests.rs"]
mod tests;
