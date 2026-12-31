//! The search state: the accepted query, the repeat, and the end of the search.
//!
//! The unit keeps no list of matches, so an edit costs no search work. See
//! `docs/responsiveness.md`.

use kvim_core::NotResident;
use kvim_core::TextBuffer;
use kvim_editor::{
    CommandContext, CommandOutcome, EditingState, SearchDirection, SearchQuery, WindowState,
};
use kvim_settings::EditorSettings;

use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::Redraw;

/// The accepted search query.
///
/// The unit keeps no list of matches, so an edit costs no search work. Each
/// frame reads the matches of its visible lines, and `n` reads the lines up to
/// the next match. See `docs/responsiveness.md`.
#[derive(Clone, Debug)]
pub(crate) struct ActiveSearch {
    pub(crate) query: SearchQuery,
}

/// The search that the editor remembers.
#[derive(Default)]
pub(super) struct SearchState {
    /// The accepted query, which `n` and `N` repeat.
    pub(super) active: Option<ActiveSearch>,
}

impl SearchState {
    /// Parses the text of one accepted search.
    ///
    /// A text that is no query reports its reason on the message line and
    /// returns nothing, so the search changes no state.
    pub(super) fn parse(text: &str, out: &mut Sinks) -> Option<SearchQuery> {
        match SearchQuery::new(text, SearchDirection::Forward) {
            Ok(query) => Some(query),
            Err(error) => {
                out.message(error.to_string(), MessageLevel::Error);
                None
            }
        }
    }

    /// Runs one valid query from the cursor of one window and remembers it.
    ///
    /// The search moves the cursor to the first match. A query that finds no
    /// match reports it on the message line and leaves the cursor in place.
    pub(super) fn run(
        &mut self,
        query: SearchQuery,
        editing: &mut EditingState,
        buffer: &TextBuffer,
        settings: &EditorSettings,
        window: &mut WindowState,
        out: &mut Sinks,
    ) -> Redraw {
        let context = CommandContext {
            buffer,
            settings,
            search: Some(&query),
        };
        let outcome = editing.search(&context, window, &query);
        self.active = Some(ActiveSearch { query });
        match outcome {
            Ok(CommandOutcome::SearchMissed) => out.message("no match", MessageLevel::Warning),
            Ok(_) => {}
            Err(NotResident) => return out.not_resident(),
        }
        Redraw::Needed
    }

    /// Ends the active search.
    ///
    /// The highlighted matches disappear, and the cursor stays where the last
    /// move left it.
    pub(super) fn end(&mut self) -> Redraw {
        if self.active.take().is_none() {
            return Redraw::Skipped;
        }
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
