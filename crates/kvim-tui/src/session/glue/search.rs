//! The `impl Session` part of the search: the accepted query, its end, and the
//! match in the file tree.

use kvim_editor::SearchDirection;

use crate::session::Session;
use crate::session::messages::MessageLevel;
use crate::session::search::SearchState;
use crate::session::types::Redraw;
use crate::tree::TreeMatchOutcome;

impl Session {
    /// Runs one accepted search query.
    pub(in crate::session) fn run_search(&mut self, text: &str) -> Redraw {
        let Some(query) = SearchState::parse(text, &mut self.out) else {
            return Redraw::Needed;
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
        let redraw = self.search.run(
            query,
            &mut self.editing,
            active.text(),
            &self.env.settings,
            &mut state,
            &mut self.out,
        );
        if let Some(slot) = self.windows.state_mut(window) {
            *slot = state;
        }
        redraw
    }

    /// Ends the active buffer search.
    ///
    /// The highlighted matches disappear, and the cursor stays where the last
    /// move left it. `Esc` and `Ctrl-C` both reach this entry point.
    pub(in crate::session) fn end_search(&mut self) -> Redraw {
        self.search.end()
    }

    /// Moves the file-tree selection to the next or the previous match.
    pub(in crate::session) fn select_tree_match(&mut self, direction: SearchDirection) -> Redraw {
        if self.sidebar.tree.select_match(direction) == TreeMatchOutcome::Missed {
            self.set_message("no match", MessageLevel::Warning);
        }
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
