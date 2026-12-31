//! The streamed search of the search picker: the rows that it holds and the
//! parts that it asks for. See `docs/files.md` and `docs/large-files.md`.

use kvim_runtime::PartDemand;
use kvim_ui::CandidateCoverage;
use kvim_workspace::{Candidate, PICKER_CANDIDATES_MAX};

use super::super::session::Redraw;
use super::PickerState;

/// The streamed search that fills the list of the search picker.
///
/// The picker holds the rows that the user reached and one screen more. It
/// asks for the next part only below that, so the full pipe stops `rg`. See
/// `docs/large-files.md`.
#[derive(Debug)]
pub(super) struct SearchFeed {
    /// The query of the running search.
    query: String,
    /// The demand of the search, once the event loop started it. Dropping it
    /// ends `rg`.
    demand: Option<PartDemand>,
    /// Whether a part of this query reached the list.
    shown: bool,
    /// Whether a part was asked for and has not arrived. The first part needs
    /// no request.
    asked: bool,
}

impl SearchFeed {
    /// Starts the feed of one query. The first part needs no request.
    pub(super) const fn new(query: String) -> Self {
        Self {
            query,
            demand: None,
            shown: false,
            asked: true,
        }
    }
}

impl PickerState {
    /// Applies one part of the search of the current query.
    pub(super) fn apply_matches(
        &mut self,
        query: &str,
        candidates: Vec<Candidate>,
        coverage: CandidateCoverage,
        complete: bool,
    ) -> Redraw {
        let Some(feed) = self.search.as_mut().filter(|feed| feed.query == query) else {
            return Redraw::Skipped;
        };
        if feed.shown {
            self.picker.extend_candidates(candidates, coverage);
        } else {
            // The first part of a new query replaces the older list.
            self.picker.set_candidates(candidates, coverage);
            feed.shown = true;
        }
        feed.asked = false;
        if complete {
            self.search = None;
        }
        self.publish_notice();
        self.refresh_preview();
        self.ask_rows();
        Redraw::Needed
    }

    /// Takes the demand of the search that the event loop just started.
    ///
    /// The demand belongs to the newest search, because the outbox holds only
    /// the newest request.
    pub(crate) fn attach_search(&mut self, demand: PartDemand) {
        if let Some(feed) = self.search.as_mut() {
            feed.demand = Some(demand);
        }
    }

    /// Asks for the next part while the list holds fewer rows than the user
    /// reached and one screen more.
    pub(super) fn ask_rows(&mut self) {
        let wanted = self
            .first_row
            .saturating_add(self.rows_visible.saturating_mul(2));
        let held = self.picker.matches().len();
        let full = self.picker.candidate_count() >= PICKER_CANDIDATES_MAX;
        let Some(feed) = self.search.as_mut() else {
            return;
        };
        let Some(demand) = feed.demand.as_ref() else {
            return;
        };
        if feed.asked || full || held >= wanted {
            return;
        }
        demand.ask_next();
        feed.asked = true;
    }
}
