//! The prompt line of the session: its text, its cursor, and the keys that
//! edit, complete, accept, and cancel it.
//!
//! See `docs/input-actions.md`.

use std::num::NonZeroU16;
use std::path::Path;

use kvim_input::{EditedLine, LineChange, PromptEdit, PromptKind, TreePrompt};
use kvim_path::WORKTREE_PATH_BYTES_MAX;
use kvim_ui::{ListItem, ListViewport};

use super::completion_walk::{CompletionWalk, PathRanks};
use super::effect::{Effects, Step};
use super::types::Redraw;
use crate::completion::{
    CompletionAsk, CompletionCycle, CompletionOutcome, LineCompletion, PathContext, PathRanked,
    command_line_ask,
};
use crate::tree::TREE_NAME_BYTES_MAX;

/// The prompt line of one session and the walk that completes its path.
pub(super) struct PromptState {
    /// The open prompt line, while one is open.
    pub(super) line: Option<PromptLine>,
    /// The workspace walk that completes the path argument of `:e`.
    ///
    /// The command line asks for the walk when it first holds a path argument,
    /// so one open line asks for exactly one walk and most lines ask for none.
    /// The session walks no directory, so the event loop hands the request to
    /// the bounded worker service. The completion then filters the collected
    /// files while the user types. See `docs/files.md`.
    pub(super) walk: CompletionWalk,
    /// The ranks of the walked files that the completion keys asked for. A
    /// whole walk is too long for the event loop, so a worker ranks it.
    pub(super) ranks: PathRanks,
}

impl Default for PromptState {
    fn default() -> Self {
        Self {
            line: None,
            walk: CompletionWalk::Unasked,
            ranks: PathRanks::default(),
        }
    }
}

/// What a prompt call needs from the coordinator.
///
/// The prompt state changes only itself. An effect names the other state that
/// the change reaches, and the coordinator applies it at once (D-039).
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub(super) enum PromptEffect {
    /// The prompt opened or closed, so the input context changed.
    ContextChanged,
    /// The text of the line changed, so the picker query and the completion
    /// walk need a second look.
    LineChanged,
    /// The line was accepted. The prompt is closed and its text leaves with the
    /// effect.
    Accepted {
        /// The prompt that read the line.
        kind: PromptKind,
        /// The accepted text.
        text: String,
    },
    /// The prompt closed without an accepted line, so what it owned closes too.
    Cancelled,
}

/// The text and the cursor position that one new prompt line starts with.
///
/// The seed is the one place that decides where an opened prompt puts its
/// cursor, so a prompt that seeds text never spreads that decision over the
/// callers. See `docs/input-actions.md`.
#[derive(Debug)]
pub(super) struct PromptSeed {
    /// The text that the line starts with.
    pub(super) text: String,
    /// The cursor position, counted in characters of `text`.
    pub(super) cursor: usize,
}

impl PromptSeed {
    /// Places the cursor after the whole text.
    ///
    /// A reader who opens a seeded prompt continues at the end of the seed,
    /// exactly as they continue after the text that they typed themselves.
    pub(super) fn after(text: String) -> Self {
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    /// Places the cursor at the end of the stem of a file name.
    ///
    /// A reader who renames a file edits the stem more often than the
    /// extension, so the cursor opens where that edit starts.
    /// [`Path::file_stem`] already treats the leading dot of a dotfile as
    /// part of the name and not a separator, so `.gitignore` keeps its whole
    /// name as the stem and the cursor opens at its end, exactly like
    /// `Makefile`, which holds no dot at all. A name with more than one dot,
    /// such as `archive.tar.gz`, places the cursor before the LAST dot,
    /// because kvim holds no table of compound extensions such as `.tar.gz`
    /// to place it earlier, and such a table would be a second vocabulary to
    /// maintain. A name with no stem, such as `.` or `..`, places the cursor
    /// at the end; a submitted rename to such a name is later refused, but
    /// the seed builds before any check runs, so it must not panic. See
    /// `docs/files.md`.
    pub(super) fn before_extension(text: String) -> Self {
        let cursor = Path::new(&text)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(text.as_str())
            .chars()
            .count();
        Self { text, cursor }
    }
}

/// Returns the largest number of characters that one prompt accepts.
///
/// A prompt reuses a byte bound here as a character count, not a byte count.
/// One character never encodes in fewer bytes than itself. Such a cap therefore
/// never stops a reader short of a text that the submission then accepts. A
/// text built from wide characters can still pass this cap and still meet the
/// byte bound at submission. That later refusal names the real limit, so the
/// reader learns the true bound instead of meeting a silent block while still
/// typing.
///
/// A rename prompt reads one entry name, so it takes [`TREE_NAME_BYTES_MAX`].
/// An add prompt reads one path, so it takes [`WORKTREE_PATH_BYTES_MAX`], the
/// bound of the whole path. The submission then applies the two bounds that one
/// path carries: every name meets [`TREE_NAME_BYTES_MAX`], and the number of
/// names meets the component bound of `kvim-path`. A path that meets both
/// bounds stays under this cap, so the cap blocks no acceptable path. See
/// `docs/files.md`.
pub(super) const fn prompt_chars_max(kind: PromptKind) -> usize {
    match kind {
        // A command line has no length bound, as in Neovim (D-022). The field
        // clips at its width, and a path argument meets the path bound where
        // the command runs.
        PromptKind::CommandLine => usize::MAX,
        // A search query has no limit (D-022, Neovim: memory only).
        PromptKind::Search => usize::MAX,
        PromptKind::Tree(TreePrompt::Search) => usize::MAX,
        PromptKind::Tree(TreePrompt::AddFile | TreePrompt::AddDirectory) => WORKTREE_PATH_BYTES_MAX,
        PromptKind::Tree(TreePrompt::Rename) => TREE_NAME_BYTES_MAX,
        PromptKind::Picker => usize::MAX,
    }
}

/// One open line prompt and the text that it holds.
///
/// The prompt is one [`EditedLine`] plus the vocabulary of this editor: the
/// kind that reads the line and the candidate list that a completion opens
/// over it. The line owns the text, the cursor, and every edit that applies at
/// that cursor, so a host reaches the identical rules through `kvim-input`. See
/// `docs/embedding.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptLine {
    /// The prompt that reads the line.
    pub(crate) kind: PromptKind,
    /// The terminal counts cells, so the generic line-input painter converts
    /// this line's byte cursor at the rendering boundary.
    pub(crate) line: EditedLine,
    /// The open completion of the line, while one candidate is written.
    ///
    /// The completion belongs to the prompt, so a closed prompt drops it and no
    /// caller keeps the two in step. See `docs/input-actions.md`.
    pub(crate) completion: Option<LineCompletion>,
    /// The persistent viewport of the open completion candidate list.
    pub(crate) completion_viewport: ListViewport,
}

impl PromptLine {
    /// Opens the line of one prompt over the text and the cursor of a seed.
    pub(super) fn opened(kind: PromptKind, seed: PromptSeed) -> Self {
        Self {
            kind,
            line: EditedLine::opened_at(seed.text, seed.cursor, prompt_chars_max(kind))
                .expect("the seed meets the limit"),
            completion: None,
            completion_viewport: ListViewport::new(0),
        }
    }

    /// Applies one edit of a prompt to the line and closes a stale candidate
    /// list.
    ///
    /// A changed line leaves the written candidate in the text, so the next
    /// completion starts from the new line. A motion changes no text and
    /// therefore leaves an open completion as it is.
    fn apply(&mut self, edit: PromptEdit) -> LineChange {
        let change = self.line.apply(edit);
        if change == LineChange::TextChanged {
            self.completion = None;
        }
        change
    }

    /// Reconciles the completion viewport with the open candidate list.
    ///
    /// `shown` is the number of candidate rows that the layout shows.
    pub(super) fn reconcile_completion(&mut self, shown: usize) {
        let Some(completion) = self.completion.as_ref() else {
            debug_assert!(false, "the completion layout belongs to an open completion");
            return;
        };
        self.completion_viewport
            .set_height_rows(u16::try_from(shown).unwrap_or(u16::MAX));
        self.completion_viewport.reconcile(
            completion
                .candidates()
                .iter()
                .map(|_| ListItem::new(NonZeroU16::MIN)),
            Some(completion.selected_row()),
        );
    }

    /// Writes pasted or literal text into the line, up to its first line break.
    pub(super) fn paste(&mut self, text: &str) -> LineChange {
        let change = self.line.insert_pasted(text);
        if change == LineChange::TextChanged {
            self.completion = None;
        }
        change
    }

    /// Writes one completion candidate into the line.
    ///
    /// The first call over one typed text asks `candidates` for the list of the
    /// line. Every later call cycles the open completion and asks nothing, so
    /// the candidates stay anchored to the text that the user typed and one
    /// cycle never narrows them.
    ///
    /// An empty candidate list changes nothing and reports nothing, because a
    /// text that names no command is a normal state of a line that the user
    /// still types.
    fn complete(
        &mut self,
        candidates: impl FnOnce(&str) -> Vec<String>,
        cycle: CompletionCycle,
    ) -> CompletionOutcome {
        let chars_max = self.line.chars_max();
        let completion = match self.completion.take() {
            Some(mut open) => {
                open.cycle(cycle);
                open
            }
            None => {
                let offered = candidates(self.line.text());
                let Some(open) = LineCompletion::open(self.line.text(), offered, chars_max, cycle)
                else {
                    return CompletionOutcome::Missed;
                };
                open
            }
        };
        let written = self.line.write(completion.selected().to_owned());
        debug_assert_eq!(
            written,
            LineChange::TextChanged,
            "`LineCompletion::open` drops every candidate above the bound of the line"
        );
        let outcome = completion.outcome();
        self.completion = Some(completion);
        outcome
    }
}

impl PromptState {
    /// Opens one line prompt over a seed.
    ///
    /// The new line asks for its own walk, and it asks when it first holds a
    /// path argument. A seeded rename line asks for none either, because the
    /// walk only ever queues for `CommandLine`.
    pub(super) fn open(&mut self, kind: PromptKind, seed: PromptSeed) -> Step<PromptEffect> {
        self.line = Some(PromptLine::opened(kind, seed));
        self.walk = CompletionWalk::Unasked;
        self.ranks.clear();
        Step {
            redraw: Redraw::Needed,
            effects: Effects::one(PromptEffect::ContextChanged),
        }
    }

    /// Applies one edit of the open prompt line.
    ///
    /// The line answers every edit that changes text or moves the cursor. The
    /// two completion keys, the accept, and the cancel end a prompt, so the line
    /// reports them back and the arms below run them. `paths` holds the values
    /// that a typed path expands with, and the completion keys read it.
    pub(super) fn edit(
        &mut self,
        edit: PromptEdit,
        paths: Option<&PathContext>,
    ) -> Step<PromptEffect> {
        let Some(prompt) = self.line.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Step::done(Redraw::Skipped);
        };
        // The prompt kind owns this policy so embedded hosts and this unit
        // apply the same empty-backspace behavior. A backspace at the start of
        // written text and `Ctrl-W` still leave the prompt open.
        let empty_backspace_cancels = edit == PromptEdit::DeleteBackward
            && prompt.line.text().is_empty()
            && prompt.kind.cancels_on_empty_backspace();
        if empty_backspace_cancels {
            return self.close();
        }
        match prompt.apply(edit) {
            LineChange::Deferred => match edit {
                PromptEdit::CompleteNext => self.complete(CompletionCycle::Next, paths),
                PromptEdit::CompletePrevious => self.complete(CompletionCycle::Previous, paths),
                PromptEdit::Cancel => self.cancel(),
                PromptEdit::Accept => self.accept(),
                _ => {
                    debug_assert!(false, "`EditedLine` answers every other edit itself");
                    Step::done(Redraw::Skipped)
                }
            },
            change => Self::follow(change),
        }
    }

    /// Follows one change of the open prompt line.
    pub(super) fn follow(change: LineChange) -> Step<PromptEffect> {
        match change {
            // A changed line changes what the picker searches for and what the
            // completion walk collects.
            LineChange::TextChanged => Step {
                redraw: Redraw::Needed,
                effects: Effects::one(PromptEffect::LineChanged),
            },
            // A motion changes no text, so neither the picker query nor the
            // completion walk needs a second look.
            LineChange::CursorMoved => Step::done(Redraw::Needed),
            LineChange::Unchanged | LineChange::Deferred => Step::done(Redraw::Skipped),
        }
    }

    /// Cancels the open prompt, or the candidate list above it.
    ///
    /// The open candidate list takes the cancel first and restores the typed
    /// text, so a second cancel closes the prompt. Only the command line
    /// completes, so no picker query changes here.
    fn cancel(&mut self) -> Step<PromptEffect> {
        let Some(prompt) = self.line.as_mut() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Step::done(Redraw::Skipped);
        };
        if let Some(completion) = prompt.completion.take() {
            let restored = prompt.line.write(completion.into_typed());
            debug_assert_eq!(
                restored,
                LineChange::TextChanged,
                "the typed text stood inside the bound of this line before the menu opened"
            );
            return Step::done(Redraw::Needed);
        }
        self.close()
    }

    /// Writes the next or the previous completion candidate into the prompt.
    ///
    /// Only the command line offers candidates today. Every other prompt reads
    /// text alone, so it ignores the two completion keys. See
    /// `docs/input-actions.md`.
    ///
    /// The producer reads the collected workspace files and no directory, so
    /// the key never waits for the filesystem.
    fn complete(
        &mut self,
        cycle: CompletionCycle,
        paths: Option<&PathContext>,
    ) -> Step<PromptEffect> {
        let Self {
            line,
            walk: completion_walk,
            ranks,
        } = self;
        let Some(prompt) = line.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Step::done(Redraw::Skipped);
        };
        if prompt.kind != PromptKind::CommandLine {
            return Step::done(Redraw::Skipped);
        }
        let outcome = if prompt.completion.is_some() {
            // An open list cycles and asks for nothing.
            prompt.complete(|_| Vec::new(), cycle)
        } else {
            match command_line_ask(prompt.line.text(), &completion_walk.files(), paths, cycle) {
                CompletionAsk::Ready(candidates) => prompt.complete(|_| candidates, cycle),
                CompletionAsk::Rank(rank) => {
                    // The line keeps its state until the worker answers.
                    ranks.queue(rank);
                    return Step::done(Redraw::Skipped);
                }
            }
        };
        match outcome {
            // A line that names no command, and a path that the collected files
            // do not hold, are both normal states of a line that the user still
            // types, so the miss reports nothing.
            CompletionOutcome::Missed => Step::done(Redraw::Skipped),
            CompletionOutcome::Completed | CompletionOutcome::Listed => Step::done(Redraw::Needed),
        }
    }

    /// Applies the answer of one rank of the walked files.
    ///
    /// Only the newest rank of the line that asked counts, and only while the
    /// line holds no open list. Any other answer is obsolete.
    pub(super) fn apply_rank(&mut self, ranked: PathRanked) -> Redraw {
        if self.ranks.waiting != Some(ranked.id) {
            return Redraw::Skipped;
        }
        self.ranks.waiting = None;
        let Some(prompt) = self.line.as_mut() else {
            return Redraw::Skipped;
        };
        if prompt.kind != PromptKind::CommandLine
            || prompt.line.text() != ranked.line
            || prompt.completion.is_some()
        {
            return Redraw::Skipped;
        }
        match prompt.complete(|_| ranked.candidates, ranked.cycle) {
            CompletionOutcome::Missed => Redraw::Skipped,
            CompletionOutcome::Completed | CompletionOutcome::Listed => Redraw::Needed,
        }
    }

    /// Takes the accepted prompt line and closes the prompt.
    ///
    /// The coordinator runs the text. The picker lives exactly as long as its
    /// prompt, so the accepted row leaves the picker with the effect.
    fn accept(&mut self) -> Step<PromptEffect> {
        let Some(prompt) = self.line.take() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Step::done(Redraw::Skipped);
        };
        self.walk = CompletionWalk::Unasked;
        self.ranks.clear();
        Step {
            redraw: Redraw::Skipped,
            effects: Effects::one(PromptEffect::Accepted {
                kind: prompt.kind,
                text: prompt.line.text().to_owned(),
            }),
        }
    }

    /// Closes the open prompt.
    ///
    /// The completion belongs to the command line, so its walk and its files
    /// leave with it and fill no list of a later line.
    fn close(&mut self) -> Step<PromptEffect> {
        self.line = None;
        self.walk = CompletionWalk::Unasked;
        self.ranks.clear();
        Step {
            redraw: Redraw::Needed,
            effects: Effects::one(PromptEffect::Cancelled),
        }
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
