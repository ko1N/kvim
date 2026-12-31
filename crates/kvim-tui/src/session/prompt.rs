//! The prompt line of the session: its text, its cursor, and the keys that
//! edit, complete, accept, and cancel it.
//!
//! See `docs/input-actions.md`.

use std::path::Path;

use kvim_input::{EditedLine, LineChange, PromptEdit, PromptKind, TreePrompt};
use kvim_path::WORKTREE_PATH_BYTES_MAX;
use kvim_ui::ListViewport;

use super::Session;
use super::pickers::CompletionWalk;
use super::types::Redraw;
use crate::completion::{
    CompletionCycle, CompletionOutcome, LineCompletion, command_line_candidates,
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
}

impl Default for PromptState {
    fn default() -> Self {
        Self {
            line: None,
            walk: CompletionWalk::Unasked,
        }
    }
}

/// The text and the cursor position that one new prompt line starts with.
///
/// The seed is the one place that decides where an opened prompt puts its
/// cursor, so a prompt that seeds text never spreads that decision over the
/// callers. See `docs/input-actions.md`.
#[derive(Debug)]
pub(super) struct PromptSeed {
    /// The text that the line starts with.
    text: String,
    /// The cursor position, counted in characters of `text`.
    cursor: usize,
}

impl PromptSeed {
    /// Places the cursor after the whole text.
    ///
    /// A reader who opens a seeded prompt continues at the end of the seed,
    /// exactly as they continue after the text that they typed themselves.
    fn after(text: String) -> Self {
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
    fn before_extension(text: String) -> Self {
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
    fn opened(kind: PromptKind, seed: PromptSeed) -> Self {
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

impl Session {
    /// Opens one line prompt and moves input to it.
    ///
    /// The prompt returns input to the scope that owned it, so a file-tree
    /// prompt returns the keys to the sidebar. [`Self::prompt_seed`] is the
    /// one place that decides what text the line starts with and where its
    /// cursor stands, so every caller opens a prompt the same way.
    pub(super) fn open_prompt(&mut self, kind: PromptKind) -> Redraw {
        let seed = self.prompt_seed(kind);
        self.prompt.line = Some(PromptLine::opened(kind, seed));
        // The new line asks for its own walk, and it asks when it first holds a
        // path argument. A seeded rename line asks for none either, because
        // `sync_completion_walk` only ever queues a walk for `CommandLine`.
        self.prompt.walk = CompletionWalk::Unasked;
        self.sync_context();
        Redraw::Needed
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
    ///
    /// The line answers every edit that changes text or moves the cursor. The
    /// two completion keys, the accept, and the cancel end a prompt that this
    /// session owns, so the line reports them back and the arms below run them.
    pub(super) fn apply_prompt(&mut self, edit: PromptEdit) -> Redraw {
        let Some(prompt) = self.prompt.line.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Redraw::Skipped;
        };
        // The prompt kind owns this policy so embedded hosts and this session
        // apply the same empty-backspace behavior. A backspace at the start of
        // written text and `Ctrl-W` still leave the prompt open.
        let empty_backspace_cancels = edit == PromptEdit::DeleteBackward
            && prompt.line.text().is_empty()
            && prompt.kind.cancels_on_empty_backspace();
        if empty_backspace_cancels {
            self.close_prompt();
            return Redraw::Needed;
        }
        match prompt.apply(edit) {
            LineChange::Deferred => match edit {
                PromptEdit::CompleteNext => self.complete_prompt(CompletionCycle::Next),
                PromptEdit::CompletePrevious => self.complete_prompt(CompletionCycle::Previous),
                PromptEdit::Cancel => self.cancel_prompt(),
                PromptEdit::Accept => self.accept_prompt(),
                _ => {
                    debug_assert!(false, "`EditedLine` answers every other edit itself");
                    Redraw::Skipped
                }
            },
            change => self.line_changed(change),
        }
    }

    /// Follows one change of the open prompt line.
    pub(super) fn line_changed(&mut self, change: LineChange) -> Redraw {
        match change {
            // A changed line changes what the picker searches for and what the
            // completion walk collects.
            LineChange::TextChanged => {
                self.sync_picker_query();
                self.sync_completion_walk();
                Redraw::Needed
            }
            // A motion changes no text, so neither the picker query nor the
            // completion walk needs a second look.
            LineChange::CursorMoved => Redraw::Needed,
            LineChange::Unchanged | LineChange::Deferred => Redraw::Skipped,
        }
    }

    /// Cancels the open prompt, or the candidate list above it.
    ///
    /// The open candidate list takes the cancel first and restores the typed
    /// text, so a second cancel closes the prompt. Only the command line
    /// completes, so no picker query changes here.
    fn cancel_prompt(&mut self) -> Redraw {
        let Some(prompt) = self.prompt.line.as_mut() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Redraw::Skipped;
        };
        if let Some(completion) = prompt.completion.take() {
            let restored = prompt.line.write(completion.into_typed());
            debug_assert_eq!(
                restored,
                LineChange::TextChanged,
                "the typed text stood inside the bound of this line before the menu opened"
            );
            return Redraw::Needed;
        }
        self.close_prompt();
        Redraw::Needed
    }

    /// Writes the next or the previous completion candidate into the prompt.
    ///
    /// Only the command line offers candidates today. Every other prompt reads
    /// text alone, so it ignores the two completion keys. See
    /// `docs/input-actions.md`.
    ///
    /// The producer reads the collected workspace files and no directory, so
    /// the key never waits for the filesystem.
    fn complete_prompt(&mut self, cycle: CompletionCycle) -> Redraw {
        let paths = self.path_context();
        let PromptState {
            line,
            walk: completion_walk,
        } = &mut self.prompt;
        let Some(prompt) = line.as_mut() else {
            debug_assert!(
                false,
                "the resolver reports a prompt edit only while one is open"
            );
            return Redraw::Skipped;
        };
        if prompt.kind != PromptKind::CommandLine {
            return Redraw::Skipped;
        }
        let outcome = prompt.complete(
            |line| command_line_candidates(line, completion_walk.files(), Some(&paths)),
            cycle,
        );
        match outcome {
            // A line that names no command, and a path that the collected files
            // do not hold, are both normal states of a line that the user still
            // types, so the miss reports nothing.
            CompletionOutcome::Missed => Redraw::Skipped,
            CompletionOutcome::Completed | CompletionOutcome::Listed => Redraw::Needed,
        }
    }

    /// Runs the accepted prompt line and closes the prompt.
    fn accept_prompt(&mut self) -> Redraw {
        let Some(prompt) = self.prompt.line.take() else {
            debug_assert!(false, "the caller holds an open prompt");
            return Redraw::Skipped;
        };
        // The picker lives exactly as long as its prompt, so the accepted row
        // leaves the session with it.
        let picker = self.picker.open.take();
        self.close_prompt();
        match prompt.kind {
            PromptKind::CommandLine => self.run_command_line(prompt.line.text()),
            PromptKind::Search => self.run_search(prompt.line.text()),
            PromptKind::Tree(tree) => self.run_tree_prompt(tree, prompt.line.text()),
            PromptKind::Picker => self.accept_picker(picker.as_ref()),
        }
    }

    /// Closes the open prompt and restores the editor mode.
    ///
    /// A picker owns its own prompt, so the closed prompt also closes the
    /// picker. The editor state below the overlay never changed, so the
    /// previous view returns exactly as it was.
    fn close_prompt(&mut self) {
        self.prompt.line = None;
        self.picker.open = None;
        // The completion belongs to the command line, so its walk and its files
        // leave the session with it and fill no list of a later line.
        self.prompt.walk = CompletionWalk::Unasked;
        self.sync_context();
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
