//! The lists that load rows: the streamed search and the ranked file walk.
//!
//! Each list holds the rows that the user reached and one screen more, and it
//! asks for more when the user scrolls to its end. See `docs/files.md` and
//! `docs/large-files.md`.

use std::sync::Arc;

use kvim_runtime::PartDemand;
use kvim_ui::CandidateCoverage;
use kvim_workspace::{Candidate, PickerRequest};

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

/// The files of one walk, which a worker ranks for each query.
#[derive(Debug)]
pub(super) struct FileListing {
    /// Every file of the walk.
    files: Arc<[Candidate]>,
    /// Whether the walk omitted a file.
    coverage: CandidateCoverage,
    /// Whether a rank runs whose answer the list waits for.
    pub(super) pending: bool,
}

impl FileListing {
    /// Keeps the files of one finished walk.
    pub(super) const fn new(files: Arc<[Candidate]>, coverage: CandidateCoverage) -> Self {
        Self {
            files,
            coverage,
            pending: false,
        }
    }
}

impl PickerState {
    /// Asks the worker for the best rows of the walk under the current query.
    ///
    /// A newer rank replaces the older one in the same slot, so only the
    /// newest answer reaches the list.
    pub(super) fn queue_rank(&mut self) {
        let rows = self.wanted_rows();
        let Some(listing) = self.listing.as_mut() else {
            return;
        };
        listing.pending = true;
        self.source_outbox = Some(PickerRequest::Rank {
            listing: Arc::clone(&listing.files),
            query: self.picker.query().to_owned(),
            rows,
        });
    }

    /// Applies the best rows of one rank of the walk.
    pub(super) fn apply_ranked(
        &mut self,
        query: &str,
        candidates: Vec<Candidate>,
        counts: (usize, usize),
    ) -> Redraw {
        let Some(listing) = self.listing.as_mut() else {
            return Redraw::Skipped;
        };
        if query != self.picker.query() {
            // The rank of the newer query is already queued.
            return Redraw::Skipped;
        }
        listing.pending = false;
        let coverage = listing.coverage;
        self.picker.set_ranked(candidates, counts, coverage);
        self.publish_notice();
        self.refresh_preview();
        self.ask_rows();
        Redraw::Needed
    }

    /// Returns the rows that the user reached and one screen more.
    fn wanted_rows(&self) -> usize {
        self.first_row
            .saturating_add(self.rows_visible.saturating_mul(2))
    }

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
        let wanted = self.wanted_rows();
        let held = self.picker.matches().len();
        if let Some(listing) = self.listing.as_ref() {
            if !listing.pending && held < wanted && held < self.picker.match_count() {
                self.queue_rank();
            }
            return;
        }
        let Some(feed) = self.search.as_mut() else {
            return;
        };
        let Some(demand) = feed.demand.as_ref() else {
            return;
        };
        if feed.asked || held >= wanted {
            return;
        }
        demand.ask_next();
        feed.asked = true;
    }
}
