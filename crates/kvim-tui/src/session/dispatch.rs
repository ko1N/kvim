//! Command dispatch of [`Session`]: the precedence chain of one semantic command.

use std::path::Path;

use super::*;

impl Session {
    /// Applies one semantic command.
    ///
    /// The window tree sees every command first, because it owns the split,
    /// focus, resize, and close commands. The editing state sees the rest.
    pub(super) fn dispatch_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        operator: Option<PendingOperator>,
    ) -> Redraw {
        // The access of the instance decides before any owner sees the command,
        // so no view-only editor reaches a text change or a workspace write.
        // See `docs/embedding.md`.
        if self.env.access == EditorAccess::ViewOnly
            && command.authority() != CommandAuthority::Read
        {
            // A refused operator key arms nothing. This is the one gate of an
            // operator that changes text, because its target only reads.
            self.resolver.abort_operator();
            return self.refuse(Refusal::ViewOnly);
        }
        // Only the buffer of a Normal mode window arms an operator, so no other
        // owner takes its target.
        if let Some(operator) = operator {
            let cleared = self.clear_message();
            let outcome = self.edit(|editing, context, window| {
                editing.apply_operator(context, window, operator, command, count, register)
            });
            self.sync_context();
            return self.report(outcome).or(cleared);
        }
        // An open question and an open prompt line own the input, exactly as
        // they do for one resolved key. See `docs/input-actions.md`.
        if let Some(redraw) = self.route_to_open_line(command) {
            return redraw;
        }
        let cleared = self.clear_message();
        // An open picker owns every key, so a picker key never reaches the
        // buffer of an editor window.
        if self.picker.open.is_some() {
            return self.picker.command(command, &self.env).or(cleared);
        }
        // The sidebar owns its own keys while it holds the focus. A command
        // that the sidebar does not own falls through, so a leader sequence
        // reaches its command from the sidebar as it does from a buffer. See
        // `docs/input-actions.md`.
        if self.sidebar_has_focus()
            && let Some(redraw) = self.apply_tree_command(command, count)
        {
            return redraw.or(cleared);
        }
        match family(command) {
            CommandFamily::Picker => return self.dispatch_picker(command, cleared),
            CommandFamily::Line => return self.dispatch_line(command),
            CommandFamily::File => return self.dispatch_file(command, cleared),
            CommandFamily::Clipboard => {
                return self.dispatch_clipboard(command, count, register, cleared);
            }
            CommandFamily::Language => return self.dispatch_language(command, cleared),
            CommandFamily::Source => return self.dispatch_source(command, cleared),
            CommandFamily::Changes => return self.dispatch_changes(command, count, cleared),
            CommandFamily::Jump => return self.dispatch_jump(command, cleared),
            CommandFamily::RecordedMotion => {
                return self.dispatch_recorded_motion(command, count, register, cleared);
            }
            CommandFamily::Search => return self.end_search().or(cleared),
            CommandFamily::Sidebar => {
                // The sidebar opens, expands the ancestors of the active
                // file, selects it, and owns the keys, so the tree bindings
                // act at once. A second `Ctrl-E` reaches the sidebar table,
                // which closes it. See `docs/input-actions.md`.
                let path = self.active_buffer().path().map(Path::to_path_buf);
                self.sidebar
                    .reveal(path.as_deref(), &mut self.windows, &self.env, &mut self.out);
                self.sync_context();
                return Redraw::Needed.or(cleared);
            }
            CommandFamily::InsertText => return self.dispatch_insert_text(command, cleared),
            CommandFamily::Rest => {}
        }
        match self.windows.apply(command) {
            WindowOutcome::Ignored => {}
            WindowOutcome::Changed => {
                self.follow_focused_window();
                // A focus move can reach the sidebar, which owns its own keys.
                self.sync_context();
                return Redraw::Needed;
            }
            WindowOutcome::Unchanged => {
                // A focus move that changes nothing reached the outer edge of
                // this editor, so the host decides what lies beyond it.
                if let Some(direction) = focus_direction(command) {
                    self.note_request(InputRequest::FocusBoundary(direction));
                }
                if matches!(
                    command,
                    Command::SplitAdaptive | Command::SplitInverseAdaptive
                ) {
                    self.set_message("not enough room for another window", MessageLevel::Error);
                    return Redraw::Needed;
                }
                return cleared;
            }
            WindowOutcome::LastWindow => {
                debug_assert!(false, "every window close passes through close_window");
            }
        }
        self.apply_editing_command(command, count, register)
            .or(cleared)
    }

    /// Opens one picker.
    fn dispatch_picker(&mut self, command: Command, cleared: Redraw) -> Redraw {
        let kind = match command {
            Command::OpenFilePicker => PickerKind::Files,
            Command::OpenRipgrepPicker => PickerKind::Search,
            Command::OpenBufferPicker => PickerKind::Buffers,
            Command::OpenChangeList => PickerKind::Changes,
            _ => {
                debug_assert!(false, "the picker family names four commands");
                return cleared;
            }
        };
        self.open_picker(kind).or(cleared)
    }

    /// Opens the command line or the search prompt.
    ///
    /// The open of a line reports nothing of its own, so the cleared message
    /// does not join its redraw.
    fn dispatch_line(&mut self, command: Command) -> Redraw {
        match command {
            Command::OpenCommandLine => {
                if self.env.presentation.command_line_embedded() {
                    return self.open_prompt(PromptKind::CommandLine);
                }
                let session = self.host.session.open();
                self.prompt.walk = CompletionWalk::Unasked;
                self.note_request(InputRequest::OpenCommandLine { session });
                Redraw::Skipped
            }
            Command::OpenSearchPrompt => self.open_prompt(PromptKind::Search),
            _ => {
                debug_assert!(false, "the line family names two commands");
                Redraw::Skipped
            }
        }
    }

    /// Saves, unloads, or closes.
    ///
    /// The file and buffer commands reach the same paths as `:w`, `:q`, and the
    /// buffer list, so both entry points behave alike.
    fn dispatch_file(&mut self, command: Command, cleared: Redraw) -> Redraw {
        match command {
            Command::SaveBuffer => self
                .save_active(AfterSave::Stay, SaveIntent::Checked)
                .or(cleared),
            Command::SaveBufferAndClose => self
                .save_active(self.close_after_save(), SaveIntent::Checked)
                .or(cleared),
            Command::SaveAllBuffers => self
                .save_all_buffers(SaveIntent::Checked, RunEnd::Stay)
                .or(cleared),
            Command::UnloadBuffer => self.unload_active().or(cleared),
            Command::CloseBuffer => self.close_active().or(cleared),
            Command::CloseWindow => self.close_window(UnsavedChanges::Protect).or(cleared),
            _ => {
                debug_assert!(false, "the file family names six commands");
                cleared
            }
        }
    }

    /// Pastes.
    ///
    /// A paste reads the system clipboard first, so the unnamed register
    /// carries an external copy as well. A paste that names another register
    /// reads that register alone, so it starts no clipboard work. See
    /// `docs/clipboard.md`.
    fn dispatch_clipboard(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        cleared: Redraw,
    ) -> Redraw {
        if Self::names_another_register(register) {
            return self
                .apply_editing_command(command, count, register)
                .or(cleared);
        }
        let paste = ClipboardWork::Paste(PendingPaste {
            command,
            count,
            register,
            target: self.paste_target(),
        });
        self.start_clipboard(paste).or(cleared)
    }

    /// Builds one bounded language request or reads the published diagnostics.
    ///
    /// None of them waits for a server.
    fn dispatch_language(&mut self, command: Command, cleared: Redraw) -> Redraw {
        match command {
            Command::GoToDefinition => self.ask_at_cursor(PositionQuestion::Definition).or(cleared),
            Command::ShowHover => self.ask_at_cursor(PositionQuestion::Hover).or(cleared),
            Command::ShowDiagnosticFloat => self.show_diagnostic_float().or(cleared),
            Command::NextDiagnostic => self.jump_diagnostic(DiagnosticJump::Next).or(cleared),
            Command::PreviousDiagnostic => {
                self.jump_diagnostic(DiagnosticJump::Previous).or(cleared)
            }
            Command::ToggleComment => self.toggle_comment().or(cleared),
            Command::ToggleFormatOnSave => self.toggle_format_on_save().or(cleared),
            _ => {
                debug_assert!(false, "the language family names seven commands");
                cleared
            }
        }
    }

    /// Moves between the annotations of the host source presentation.
    fn dispatch_source(&mut self, command: Command, cleared: Redraw) -> Redraw {
        let moved = match command {
            Command::NextSourceAnnotation => self.next_source_annotation(),
            Command::PreviousSourceAnnotation => self.previous_source_annotation(),
            _ => {
                debug_assert!(false, "the source family names two commands");
                return cleared;
            }
        };
        moved.unwrap_or(Redraw::Skipped).or(cleared)
    }

    /// Steps between the changes of the buffer, shows one, or ends them.
    ///
    /// The steps record no jump, as the diagnostic steps do.
    fn dispatch_changes(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        cleared: Redraw,
    ) -> Redraw {
        match command {
            Command::NextChange => self.step_change(true, count).or(cleared),
            Command::PreviousChange => self.step_change(false, count).or(cleared),
            Command::ShowChange => self.show_change().or(cleared),
            Command::RestoreChange => self.restore_change().or(cleared),
            Command::MarkChangesSeen => self.mark_changes_seen().or(cleared),
            Command::ToggleFollow => self.toggle_follow().or(cleared),
            _ => {
                debug_assert!(false, "the change family names six commands");
                cleared
            }
        }
    }

    /// Steps through the jump list of the focused window.
    ///
    /// Both steps read the recorded positions and start no request of their
    /// own.
    fn dispatch_jump(&mut self, command: Command, cleared: Redraw) -> Redraw {
        let direction = match command {
            Command::JumpBack => JumpDirection::Backward,
            Command::JumpForward => JumpDirection::Forward,
            _ => {
                debug_assert!(false, "the jump family names two commands");
                return cleared;
            }
        };
        self.jump(direction).or(cleared)
    }

    /// Applies a motion that Vim records as a jump.
    ///
    /// Every other motion, and every half-page and full-page move, records
    /// nothing. The same key as the target of an operator moves inside one
    /// change, so it records nothing either. See `docs/input-actions.md`.
    fn dispatch_recorded_motion(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        cleared: Redraw,
    ) -> Redraw {
        self.record_jump();
        self.apply_editing_command(command, count, register)
            .or(cleared)
    }

    /// Applies one Insert-mode text entry.
    ///
    /// The Insert scope binds these four keys, because none of them types a
    /// character.
    fn dispatch_insert_text(&mut self, command: Command, cleared: Redraw) -> Redraw {
        match command {
            Command::InsertLineBreak => self.insert_line_break().or(cleared),
            Command::DeleteCharacterBefore => self.delete_character_before().or(cleared),
            Command::DeleteWordBefore => self.delete_word_before().or(cleared),
            Command::InsertIndent => self.insert_indent().or(cleared),
            _ => {
                debug_assert!(false, "the insert-text family names four commands");
                cleared
            }
        }
    }
}

/// The owner that one command routes to, once the access gate, the pending
/// operator, the open line, the open picker, and the focused sidebar have all
/// declined it.
///
/// The families follow what the session does with a command, not the display
/// groups of `kvim-input`: `SearchNext` is a search command there and a
/// recorded motion here. A command that names no family goes to the window
/// tree, and then to the editing state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommandFamily {
    /// Opens a picker.
    Picker,
    /// Opens the command line or the search prompt.
    Line,
    /// Saves, unloads, or closes a buffer or a window.
    File,
    /// Pastes through the system clipboard.
    Clipboard,
    /// Asks the language services, jumps between diagnostics, or toggles a
    /// language setting.
    Language,
    /// Moves between source annotations.
    Source,
    /// Steps between the changes of a buffer, shows one, or ends them.
    Changes,
    /// Steps through the jump list.
    Jump,
    /// A motion that records a jump.
    RecordedMotion,
    /// Ends the accepted search.
    Search,
    /// Reveals the active file in the sidebar.
    Sidebar,
    /// An Insert-mode text entry.
    InsertText,
    /// Every other command: the window tree and the editing state.
    Rest,
}

/// Returns the family that routes one command.
const fn family(command: Command) -> CommandFamily {
    match command {
        Command::OpenFilePicker
        | Command::OpenRipgrepPicker
        | Command::OpenBufferPicker
        | Command::OpenChangeList => CommandFamily::Picker,
        Command::OpenCommandLine | Command::OpenSearchPrompt => CommandFamily::Line,
        Command::SaveBuffer
        | Command::SaveBufferAndClose
        | Command::SaveAllBuffers
        | Command::UnloadBuffer
        | Command::CloseBuffer
        | Command::CloseWindow => CommandFamily::File,
        Command::PasteAfter | Command::PasteBefore => CommandFamily::Clipboard,
        Command::GoToDefinition
        | Command::ShowHover
        | Command::ShowDiagnosticFloat
        | Command::NextDiagnostic
        | Command::PreviousDiagnostic
        | Command::ToggleComment
        | Command::ToggleFormatOnSave => CommandFamily::Language,
        Command::NextSourceAnnotation | Command::PreviousSourceAnnotation => CommandFamily::Source,
        Command::NextChange
        | Command::PreviousChange
        | Command::ShowChange
        | Command::RestoreChange
        | Command::MarkChangesSeen
        | Command::ToggleFollow => CommandFamily::Changes,
        Command::JumpBack | Command::JumpForward => CommandFamily::Jump,
        Command::MoveFirstLine
        | Command::MoveLastLine
        | Command::MoveMatchingBracket
        | Command::SearchNext
        | Command::SearchPrevious => CommandFamily::RecordedMotion,
        Command::EndSearch => CommandFamily::Search,
        Command::RevealInFileTree => CommandFamily::Sidebar,
        Command::InsertLineBreak
        | Command::DeleteCharacterBefore
        | Command::DeleteWordBefore
        | Command::InsertIndent => CommandFamily::InsertText,
        _ => CommandFamily::Rest,
    }
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
