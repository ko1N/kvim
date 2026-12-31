//! The search of the session: the accepted query, the repeat, and the match
//! in the file tree.

use kvim_editor::{CommandContext, CommandOutcome, SearchDirection, SearchQuery};

use super::Session;
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::tree::TreeMatchOutcome;

/// The accepted search query.
///
/// The session keeps no list of matches, so an edit costs no search work. Each
/// frame reads the matches of its visible lines, and `n` reads the lines up to
/// the next match. See `docs/responsiveness.md`.
#[derive(Clone, Debug)]
pub(crate) struct ActiveSearch {
    pub(crate) query: SearchQuery,
}

/// The search that the session remembers.
#[derive(Default)]
pub(super) struct SearchState {
    /// The accepted query, which `n` and `N` repeat.
    pub(super) active: Option<ActiveSearch>,
}

impl Session {
    /// Runs one accepted search query.
    pub(super) fn run_search(&mut self, text: &str) -> Redraw {
        let query = match SearchQuery::new(text, SearchDirection::Forward) {
            Ok(query) => query,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        // The query is valid, so the search moves the cursor to its first
        // match. Vim treats that move as a jump, so the position under the
        // search prompt joins the list before the move. A query that finds no
        // match records the line that the cursor already holds, which the list
        // folds into the entry that names it.
        self.record_jump();
        let Some(active) = self.buffers.get(self.active()) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Redraw::Skipped;
        };
        let window = self.windows.focused_window();
        let Some(mut state) = self.windows.state(window) else {
            debug_assert!(false, "the layout always keeps the focused window visible");
            return Redraw::Needed;
        };
        let context = CommandContext {
            buffer: active.text(),
            settings: &self.env.settings,
            search: Some(&query),
        };
        let outcome = self.editing.search(&context, &mut state, &query);
        if let Some(slot) = self.windows.state_mut(window) {
            *slot = state;
        }
        self.search.active = Some(ActiveSearch { query });
        if outcome == CommandOutcome::SearchMissed {
            self.set_message("no match", MessageLevel::Warning);
        }
        Redraw::Needed
    }

    /// Ends the active buffer search.
    ///
    /// The highlighted matches disappear, and the cursor stays where the last
    /// move left it. `Esc` and `Ctrl-C` both reach this entry point.
    pub(super) fn end_search(&mut self) -> Redraw {
        if self.search.active.take().is_none() {
            return Redraw::Skipped;
        }
        Redraw::Needed
    }

    /// Moves the file-tree selection to the next or the previous match.
    pub(super) fn select_tree_match(&mut self, direction: SearchDirection) -> Redraw {
        if self.sidebar.tree.select_match(direction) == TreeMatchOutcome::Missed {
            self.set_message("no match", MessageLevel::Warning);
        }
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
