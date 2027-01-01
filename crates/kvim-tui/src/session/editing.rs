//! The text edits of the session: one edit transaction on a buffer, the typed
//! text of Insert mode, the indent, the comment toggle, and the cursor of the
//! focused window.
//!
//! Every change of a text passes `edit_buffer`, which also moves the findings
//! and the positions of each window. See `docs/text-model.md`.

use std::mem;
use std::num::{NonZeroU8, NonZeroU32};

use kvim_core::{LineIndex, TextBuffer, TextRead};
use kvim_editor::{
    AutoIndent, CommandOutcome, Cursor, EditContext, EditingState, MoveDirection, Selection,
    WindowState, selection_move_indent_line,
};
use kvim_input::{Command, Mode, PromptEdit};
use kvim_ui::{DialogKey, WindowId};
use kvim_workspace::{BufferId, FileBuffer, FileTarget};

use super::Session;
use super::residency::{EditRequest, EditRun};
use super::types::Redraw;
use crate::embed::{EditorAccess, Refusal};
use crate::finding_moves::Replaced;

impl Session {
    /// Routes one command to the open question or the open prompt line.
    ///
    /// [`PromptEdit::of_command`] owns the prompt mapping. An open dialog
    /// consumes every command that reached this boundary.
    pub(super) fn route_to_open_line(&mut self, command: Command) -> Option<Redraw> {
        if self.confirmation.is_open() {
            return Some(self.drive_confirmation_key(DialogKey::Unsupported));
        }
        // An open picker owns its own chords above the query line, so only the
        // prompt commands reach the line itself.
        let edit = PromptEdit::of_command(command)?;
        self.prompt.line.as_ref()?;
        Some(self.apply_prompt(edit))
    }

    /// Applies one command to the buffer of the focused window.
    ///
    /// A deferred paste reaches the same entry point after its system clipboard
    /// read resolved, so both paths run the identical transition.
    pub(super) fn apply_editing_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    ) -> Redraw {
        let Ok(auto) = self.auto_indent(command) else {
            return self.out.not_resident();
        };
        self.run_request(EditRequest::Command {
            command,
            count,
            auto,
            register,
        })
    }

    /// Points the session at the buffer of the focused window.
    ///
    /// A focus change, a split, and a close all move the focus. The session
    /// follows one active buffer, so it must follow that move. Otherwise a key
    /// would change a buffer that the focused window does not show.
    ///
    /// The move changes no cursor. Every window owns its cursor, its selection
    /// anchor, and its viewport, so a return to a window resumes exactly where
    /// it was. See `docs/windows.md`.
    pub(super) fn follow_focused_window(&mut self) {
        let window = self.windows.focused_window();
        let Some(buffer) = self.windows.buffer(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        if self.follow.followed == buffer {
            return;
        }
        // A waiting operator belongs to the buffer that its key named.
        self.resolver.abort_operator();
        self.leave_edited_buffer();
        self.follow.followed = buffer;
        self.recent.touch(buffer);
        self.debug_assert_recent_loaded();
        let path = self
            .buffers
            .get(buffer)
            .and_then(FileBuffer::target)
            .map(FileTarget::location);
        self.out.reduction.events.note_active_file(path);

        // The search belongs to the previous buffer.
        self.search.active = None;
        // The key context follows the reset mode in the same step, so the shown
        // mode and the key resolution always agree.
        self.sync_context();
    }

    /// Returns the selection that the focused window shows.
    ///
    /// The mode is global and belongs to the focused window, so no other window
    /// holds a selection.
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        let state = self.windows.state(self.windows.focused_window())?;
        // A selection that reaches text that is not resident shows no range.
        self.editing.selection(self.buffer(), &state).ok()?
    }

    /// Returns the cursor of the focused window.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        let Some(state) = self.windows.state(self.windows.focused_window()) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return Cursor::ORIGIN;
        };
        state.cursor()
    }

    /// Places the cursor of the focused window at a line and a column.
    ///
    /// The command line `:<number>` and a language-service jump both reach this
    /// entry point. The caller reconciles the viewports afterwards.
    pub(super) fn place_cursor(&mut self, line: usize, column: usize) {
        let Some(active) = self.buffers.get(self.active()) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return;
        };
        let window = self.windows.focused_window();
        let Some(state) = self.windows.state_mut(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return;
        };
        // A line that is not resident keeps the cursor of the window.
        let _ = self.editing.move_to(active.text(), state, line, column);
    }

    /// Returns the automatic indent that one command uses for a new line.
    ///
    /// Only `o`, `O`, a Visual selection move, and a repeat of one of them read
    /// the value. The session asks the accepted analysis of the current buffer
    /// version, and falls back to the previous-line rule when no result
    /// answers. The editor never waits for a parse result. See
    /// `docs/language-services.md`.
    fn auto_indent(&self, command: Command) -> TextRead<AutoIndent> {
        // `.` opens its line with the indent of the command that it repeats.
        let command = match command {
            Command::RepeatChange => self.editing.repeated_command().unwrap_or(command),
            _ => command,
        };
        let buffer = self.buffer();
        let cursor_line = self.cursor().line();
        // The moved block lands behind one line, so it takes the indent of a new
        // line at the end of that line. Only the editor knows which line that
        // is, because the line follows from the selection and the direction.
        if let Some(direction) = MoveDirection::of_command(command) {
            let landing = match self.selection() {
                Some(selection) => selection_move_indent_line(buffer, selection, direction)?,
                None => None,
            };
            let Some(line) = landing else {
                return Ok(AutoIndent::PreviousLine);
            };
            return self.indent_level_after(line);
        }
        let byte = match command {
            // The new line opens after the text of the cursor line.
            Command::OpenLineBelow => return self.indent_level_after(cursor_line),
            // The new line opens before the text of the cursor line.
            Command::OpenLineAbove => buffer.char_to_byte(buffer.line_start(cursor_line)?)?.get(),
            // Every other command ignores the value.
            _ => return Ok(AutoIndent::PreviousLine),
        };
        Ok(self.indent_level(byte))
    }

    /// Returns the syntax indent for a new line behind the text of one line.
    fn indent_level_after(&self, line: LineIndex) -> TextRead<AutoIndent> {
        let buffer = self.buffer();
        let end = buffer.line_len_chars(line)?;
        let Ok(column) = buffer.source_column(line, end)? else {
            return Ok(AutoIndent::PreviousLine);
        };
        Ok(self.indent_level(
            buffer
                .char_to_byte(buffer.column_to_char(line, column)?)?
                .get(),
        ))
    }

    /// Returns the syntax indent for a new line at one byte offset.
    fn indent_level(&self, byte: usize) -> AutoIndent {
        let revision = self.buffer().revision();
        self.analysis
            .buffers
            .get(&self.active())
            .and_then(|entry| entry.syntax.indent_level(revision, byte))
            .map_or(AutoIndent::PreviousLine, |level| {
                AutoIndent::Levels(level.get())
            })
    }

    /// Toggles the line comment of the cursor line or of the selection.
    ///
    /// Only a language adapter knows the comment token of a path, so the
    /// session reads it here and hands it to the editor. A buffer without an
    /// adapter, or a language without a line token, stays unchanged and the
    /// message line reports the reason.
    pub(super) fn toggle_comment(&mut self) -> Redraw {
        let comment = self
            .active_buffer()
            .path()
            .and_then(|path| self.analysis.languages.adapter(path).ok())
            .and_then(|adapter| adapter.comment().line_token());
        self.run_request(EditRequest::ToggleComment(comment))
    }

    /// Returns the number of cells that one indent level takes in the active
    /// buffer.
    ///
    /// Only a language adapter knows the width of its language, so the session
    /// reads it here and hands it to the editor, exactly as it does for the
    /// comment token. A buffer that no adapter serves answers `None`, so the
    /// settings width applies. `EditorSettings` owns the resolution order. See
    /// `docs/settings.md`.
    pub(in crate::session) fn language_indent_width(&self, buffer: BufferId) -> Option<NonZeroU8> {
        self.buffers
            .get(buffer)
            .and_then(FileBuffer::path)
            .and_then(|path| self.analysis.languages.adapter(path).ok())
            .map(|adapter| adapter.indent_rule().width)
    }

    /// Runs one change against the buffer, the registers, and the focused
    /// viewport.
    ///
    /// The change runs in place and reads every line. Its caller built it from
    /// text that the loop already holds, such as one transaction. A command of
    /// the user goes through `run_request`, which can leave for a worker.
    ///
    /// The viewport travels out of the window tree and back in one place, so no
    /// caller can lose a scroll position.
    pub(super) fn edit<F>(&mut self, change: F) -> CommandOutcome
    where
        F: FnOnce(
            &mut EditingState,
            &mut EditContext<'_>,
            &mut WindowState,
        ) -> TextRead<kvim_editor::CommandResult>,
    {
        let window = self.windows.focused_window();
        let Some(mut state) = self.windows.state(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return CommandOutcome::Unhandled;
        };
        let mut editing = mem::take(&mut self.editing);
        let outcome = self.edit_buffer(
            self.active(),
            Some(window),
            &mut editing,
            &mut state,
            change,
        );
        self.editing = editing;
        outcome
    }

    /// Runs one change against a named buffer and one view of it.
    ///
    /// The buffer can be hidden, so the caller holds the editing state and the
    /// view. `owner` names the window that receives that view. Without an owner
    /// the view is discarded.
    pub(super) fn edit_buffer<F>(
        &mut self,
        buffer: BufferId,
        owner: Option<WindowId>,
        editing: &mut EditingState,
        state: &mut WindowState,
        change: F,
    ) -> CommandOutcome
    where
        F: FnOnce(
            &mut EditingState,
            &mut EditContext<'_>,
            &mut WindowState,
        ) -> TextRead<kvim_editor::CommandResult>,
    {
        let language_indent_width = self.language_indent_width(buffer);
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return CommandOutcome::Unhandled;
        };
        // The tree move reads the text as it was before the change, so the
        // snapshot must exist before the command runs. It shares the rope, so
        // it costs no text memory.
        let before = file.text().snapshot();
        let mut context = EditContext {
            buffer: file.text_mut(),
            settings: &self.env.settings,
            search: self.search.active.as_ref().map(|search| &search.query),
            language_indent_width,
            registers: &mut self.registers,
        };
        // The text of a loaded buffer holds no pin, so the change reads every
        // line. Only a command of the focused window runs on a pinned copy.
        let Ok(result) = change(editing, &mut context, state) else {
            debug_assert!(false, "a text without pins reads every line");
            return CommandOutcome::Unhandled;
        };
        let run = EditRun {
            outcome: result.outcome(),
            transaction: result.transaction().cloned(),
        };
        self.finish_edit(buffer, owner, &before, *state, &run)
    }

    /// Moves everything that follows the text of one buffer over one run.
    ///
    /// `before` is the text in front of the run, and the buffer already holds
    /// the text behind it. `owner` receives `view`, the view that the run left.
    pub(in crate::session) fn finish_edit(
        &mut self,
        buffer: BufferId,
        owner: Option<WindowId>,
        before: &TextBuffer,
        view: WindowState,
        run: &EditRun,
    ) -> CommandOutcome {
        let outcome = run.outcome;
        let applied = run.transaction.as_ref();
        // Every text change passes one access gate before it reaches this
        // point, so a view-only editor produces no transaction at all. See
        // `docs/embedding.md`.
        debug_assert!(
            self.env.access == EditorAccess::ReadWrite || applied.is_none(),
            "view-only access refuses every text change before the buffer sees it"
        );
        let Some(after) = self.buffers.get(buffer).map(|file| file.text().revision()) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return CommandOutcome::Unhandled;
        };
        self.advance_syntax(buffer, before, after, applied);
        self.synchronize_language(buffer, before, after, applied);
        if let Some(slot) = owner.and_then(|window| self.windows.state_mut(window)) {
            *slot = view;
        }
        if after != before.revision() {
            if buffer == self.active() && self.source_presentation_is_active() {
                self.source.presentation = None;
            }
            self.move_findings(buffer, before);
            self.move_incoming(buffer);
            self.text_changed(buffer, owner);
            self.queue_recovery_checkpoint(buffer);
        }
        outcome
    }

    /// Moves the findings of one buffer over the change that it just took.
    ///
    /// A transaction, an undo, and a redo all name the ranges that they
    /// replaced, so the findings follow each one. The cost follows the number
    /// of findings and of replaced ranges, and not the size of the text.
    pub(in crate::session) fn move_findings(&mut self, buffer: BufferId, before: &TextBuffer) {
        if self.language.findings(buffer).is_empty() {
            return;
        }
        let Some(file) = self.buffers.get(buffer) else {
            debug_assert!(false, "the caller names a loaded buffer");
            return;
        };
        let text = file.text();
        let Some(crossed) = text.history_move() else {
            return;
        };
        if text.version().get() != before.version().get() + 1 {
            // The buffer names the ranges of its last change alone.
            debug_assert!(false, "one command changes the text of a buffer once");
            return;
        }
        // The conversion reads the ends of each replaced range, which the
        // change itself holds.
        let Ok(replaced) = Replaced::by_last_change(before, text) else {
            debug_assert!(false, "the ends of a change are resident");
            return;
        };
        self.language.follow_edit(buffer, &replaced, crossed);
    }

    /// Inserts one typed character while Insert mode is active.
    ///
    /// The shared resolver routes every printable key of the Insert scope to
    /// this text owner, so the session compares no key.
    pub(super) fn insert_typed(&mut self, value: char) -> Redraw {
        let mut text = [0_u8; 4];
        self.insert_owned_text(value.encode_utf8(&mut text))
    }

    /// Inserts one run of literal text while Insert mode is active.
    ///
    /// One typed key, one bounded paste, and one host-supplied literal all
    /// reach this owner, so all three follow the identical rule.
    pub(super) fn insert_owned_text(&mut self, text: &str) -> Redraw {
        if text.is_empty() {
            return Redraw::Skipped;
        }
        // Literal text names no target, so it never completes an operator.
        self.resolver.abort_operator();
        // An open dialog owns pasted text but does not treat it as an answer.
        if self.confirmation.is_open() {
            return Redraw::Skipped;
        }
        if let Some(prompt) = self.prompt.line.as_mut() {
            let change = prompt.paste(text);
            return self.line_changed(change);
        }
        if self.env.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        if self.editing.mode() != Mode::Insert {
            return Redraw::Skipped;
        }
        self.run_request(EditRequest::InsertText(text.to_owned()))
    }

    /// Opens a line break at the cursor.
    ///
    /// The `editor` module owns every text rule, so the break reaches its entry
    /// point. The break opens at the cursor, so the syntax indent answers for
    /// that byte offset.
    pub(super) fn insert_line_break(&mut self) -> Redraw {
        let buffer = self.buffer();
        let byte = self
            .cursor()
            .position(buffer)
            .and_then(|position| buffer.char_to_byte(position));
        let Ok(byte) = byte else {
            return self.out.not_resident();
        };
        let auto = self.indent_level(byte.get());
        self.run_request(EditRequest::LineBreak(auto))
    }

    /// Removes the character before the cursor.
    pub(super) fn delete_character_before(&mut self) -> Redraw {
        self.run_request(EditRequest::DeleteBackward)
    }

    /// Removes the word before the cursor.
    ///
    /// The delete also removes the blanks between the cursor and that word, so
    /// `Ctrl-W` matches Vim, readline, and every terminal shell.
    pub(super) fn delete_word_before(&mut self) -> Redraw {
        self.run_request(EditRequest::DeleteWordBackward)
    }

    /// Inserts one indent step.
    ///
    /// The indent settings decide between one tab character and the spaces of
    /// one indent level. `EditorSettings` resolves that width against the
    /// language of the buffer, so the tab key steps by the same width as the
    /// automatic indent and the `<` and `>` commands. See `docs/settings.md`.
    pub(super) fn insert_indent(&mut self) -> Redraw {
        let indent = self.env.settings.indent;
        let text = if indent.expand_tab {
            let columns = indent.indent_columns(self.language_indent_width(self.active()));
            " ".repeat(usize::from(columns.get()))
        } else {
            "\t".to_owned()
        };
        self.run_request(EditRequest::InsertText(text))
    }
}

/// The message that a comment toggle without a line-comment token shows.
pub(super) const NO_COMMENT_TOKEN_NOTE: &str =
    "no language adapter provides a line-comment token for this buffer";

#[cfg(test)]
#[path = "editing_tests.rs"]
mod tests;
