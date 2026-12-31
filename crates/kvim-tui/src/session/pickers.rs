//! The picker slot: the picker that covers the terminal, while one is open.
//!
//! A picker reads the workspace off the event loop. The unit builds the request
//! and rejects an obsolete result. See `docs/responsiveness.md`.

use std::sync::Arc;

use kvim_input::Command;
use kvim_runtime::PartDemand;
use kvim_workspace::{
    Candidate, PickerKind, PickerRequest, PickerResult, PickerSlot as RequestSlot,
};

use super::env::Env;
use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::Redraw;
use crate::picker::{PickerFailure, PickerState, RIPGREP_MISSING_NOTE, picker_areas};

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

impl PickerSlot {
    /// Opens one picker over the complete terminal.
    ///
    /// The buffer picker receives its candidates at once, and the other two ask
    /// the bounded services for theirs. See `docs/files.md`.
    pub(super) fn open(&mut self, kind: PickerKind, buffers: Vec<Candidate>, env: &Env) {
        let mut picker = PickerState::open(kind, Arc::clone(&env.root), buffers);
        picker.set_preview_rows(usize::from(env.area.height));
        // The walk asks for its first rank with the rows of the layout.
        picker.reconcile(usize::from(picker_areas(env.area).results.height));
        self.open = Some(picker);
    }

    /// Applies one semantic command while the picker owns the keys.
    pub(super) fn command(&mut self, command: Command, env: &Env) -> Redraw {
        // The picker holds no terminal size, so the half-page step reads the
        // visible result rows from the layout, as the scroll path does.
        let rows_visible = usize::from(picker_areas(env.area).results.height);
        let Some(picker) = self.open.as_mut() else {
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

    /// Moves the query of the open picker to the text of its prompt.
    pub(super) fn sync_query(&mut self, query: Option<&str>) {
        let (Some(query), Some(picker)) = (query, self.open.as_mut()) else {
            return;
        };
        picker.set_query(query);
    }

    /// Takes the picker request that the event loop must submit.
    pub(super) fn take_request(&mut self) -> Option<PickerRequest> {
        self.open.as_mut()?.take_request()
    }

    /// Gives the demand of the started search to the open picker.
    ///
    /// Without an open picker the demand drops here, which ends the search.
    pub(super) fn attach_search(&mut self, demand: PartDemand) {
        if let Some(picker) = self.open.as_mut() {
            picker.attach_search(demand);
        }
    }

    /// Applies one completed picker operation as one state transition.
    ///
    /// A result that reaches no open picker changes nothing, because the reader
    /// already closed the overlay that asked for it.
    pub(super) fn apply_result(&mut self, result: PickerResult, env: &Env) -> Redraw {
        let Some(picker) = self.open.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.apply_result(result);
        self.reconcile(env);
        redraw
    }

    /// Reports that one picker request produced no result.
    ///
    /// A missing external command is a normal state. The editor names it once
    /// and stays fully usable without the search picker.
    pub(super) fn abandon(
        &mut self,
        slot: RequestSlot,
        failure: PickerFailure,
        out: &mut Sinks,
    ) -> Redraw {
        let Some(picker) = self.open.as_mut() else {
            return Redraw::Skipped;
        };
        let redraw = picker.abandon(slot, failure);
        if failure == PickerFailure::CommandMissing && !self.ripgrep_reported {
            self.ripgrep_reported = true;
            out.message(RIPGREP_MISSING_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        redraw
    }

    /// Moves the visible result rows so the selected row stays visible.
    pub(super) fn reconcile(&mut self, env: &Env) {
        let rows = usize::from(picker_areas(env.area).results.height);
        if let Some(picker) = self.open.as_mut() {
            picker.reconcile(rows);
        }
    }
}

#[cfg(test)]
#[path = "pickers_tests.rs"]
mod tests;
