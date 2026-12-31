//! The prompt line of the session: opening it, the edit keys that reach it, and
//! the applier of its effects.
//!
//! The prompt state lives in `session/prompt.rs`. This file holds what needs
//! the rest of the session: the seed of a rename, the path values of a
//! completion, the picker that shares the prompt, and the line that an accepted
//! prompt runs. See `docs/input-actions.md`.

use kvim_input::{PromptEdit, PromptKind, TreePrompt};

use kvim_input::LineChange;

use super::super::effect::Step;
use super::super::prompt::{PromptEffect, PromptSeed, PromptState};
use crate::session::Session;
use crate::session::types::Redraw;

impl Session {
    /// Opens one line prompt and moves input to it.
    ///
    /// The prompt returns input to the scope that owned it, so a file-tree
    /// prompt returns the keys to the sidebar. [`Self::prompt_seed`] is the
    /// one place that decides what text the line starts with and where its
    /// cursor stands, so every caller opens a prompt the same way.
    pub(in crate::session) fn open_prompt(&mut self, kind: PromptKind) -> Redraw {
        let seed = self.prompt_seed(kind);
        let step = self.prompt.open(kind, seed);
        self.apply_prompt_step(step)
    }

    /// Returns the text and the cursor that a new prompt line starts with.
    ///
    /// Every prompt starts empty, except the rename prompt, which starts with
    /// the name of the selected entry. A reader who wants to change one
    /// character of a long name then edits it in place, instead of typing the
    /// whole name again. Every prompt places the cursor after its text,
    /// except the rename prompt, which opens at the end of the stem, before
    /// the extension, because a reader edits the stem more often. See
    /// [`PromptSeed::before_extension`].
    ///
    /// A rename prompt while no entry is selected still starts empty; the
    /// submitted rename then reports [`TreeRefusal::NoSelection`], exactly as
    /// it did before the prompt seeded a name. See `docs/files.md`.
    fn prompt_seed(&mut self, kind: PromptKind) -> PromptSeed {
        match kind {
            PromptKind::Tree(TreePrompt::Rename) => {
                PromptSeed::before_extension(self.sidebar.tree.begin_rename().unwrap_or_default())
            }
            PromptKind::CommandLine
            | PromptKind::Search
            | PromptKind::Tree(
                TreePrompt::AddFile | TreePrompt::AddDirectory | TreePrompt::Search,
            )
            | PromptKind::Picker => PromptSeed::after(String::new()),
        }
    }

    /// Applies one edit of the open prompt line.
    pub(in crate::session) fn apply_prompt(&mut self, edit: PromptEdit) -> Redraw {
        // Only the two completion keys read the path values.
        let paths = matches!(
            edit,
            PromptEdit::CompleteNext | PromptEdit::CompletePrevious
        )
        .then(|| self.path_context());
        let step = self.prompt.edit(edit, paths.as_ref());
        self.apply_prompt_step(step)
    }

    /// Follows one change of the open prompt line.
    pub(in crate::session) fn line_changed(&mut self, change: LineChange) -> Redraw {
        self.apply_prompt_step(PromptState::follow(change))
    }

    /// Applies the effects of one prompt call, in order, and returns the redraw.
    fn apply_prompt_step(&mut self, step: Step<PromptEffect>) -> Redraw {
        let mut redraw = step.redraw;
        for effect in step.effects.drain() {
            match effect {
                PromptEffect::ContextChanged => self.sync_context(),
                PromptEffect::LineChanged => {
                    self.sync_picker_query();
                    self.prompt
                        .walk
                        .sync(self.prompt.line.as_ref(), &self.env.root);
                }
                PromptEffect::Accepted { kind, text } => {
                    // The picker lives exactly as long as its prompt, so the
                    // accepted row leaves the session with it.
                    let picker = self.picker.open.take();
                    self.sync_context();
                    redraw = match kind {
                        PromptKind::CommandLine => self.run_command_line(&text),
                        PromptKind::Search => self.run_search(&text),
                        PromptKind::Tree(tree) => self.run_tree_prompt(tree, &text),
                        PromptKind::Picker => self.accept_picker(picker.as_ref()),
                    };
                }
                PromptEffect::Cancelled => {
                    self.picker.open = None;
                    self.sync_context();
                }
            }
        }
        redraw
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
