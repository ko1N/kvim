//! Command dispatch of [`Session`]: the precedence chain of one semantic command.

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
            return self.apply_picker_command(command).or(cleared);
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
        match command {
            Command::OpenFilePicker => return self.open_picker(PickerKind::Files).or(cleared),
            Command::OpenRipgrepPicker => return self.open_picker(PickerKind::Search).or(cleared),
            Command::OpenBufferPicker => return self.open_picker(PickerKind::Buffers).or(cleared),
            Command::OpenCommandLine => {
                if self.env.presentation.command_line_embedded() {
                    return self.open_prompt(PromptKind::CommandLine);
                }
                let session = self.host.session.open();
                self.prompt.walk = CompletionWalk::Unasked;
                self.note_request(InputRequest::OpenCommandLine { session });
                return Redraw::Skipped;
            }
            Command::OpenSearchPrompt => return self.open_prompt(PromptKind::Search),
            // The file and buffer commands reach the same paths as `:w`, `:q`,
            // and the buffer list, so both entry points behave alike.
            Command::SaveBuffer => {
                return self
                    .save_active(AfterSave::Stay, SaveIntent::Checked)
                    .or(cleared);
            }
            Command::SaveBufferAndClose => {
                return self
                    .save_active(self.close_after_save(), SaveIntent::Checked)
                    .or(cleared);
            }
            Command::SaveAllBuffers => {
                return self
                    .save_all_buffers(SaveIntent::Checked, RunEnd::Stay)
                    .or(cleared);
            }
            Command::UnloadBuffer => return self.unload_active().or(cleared),
            Command::CloseBuffer => return self.close_active().or(cleared),
            Command::CloseWindow => {
                return self.close_window(UnsavedChanges::Protect).or(cleared);
            }
            Command::ToggleComment => return self.toggle_comment().or(cleared),
            // A paste reads the system clipboard first, so the unnamed register
            // carries an external copy as well. A paste that names another
            // register reads that register alone, so it starts no clipboard
            // work. See `docs/clipboard.md`.
            Command::PasteAfter | Command::PasteBefore => {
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
                return self.start_clipboard(paste).or(cleared);
            }
            // The language commands build one bounded request or read the
            // published diagnostics. None of them waits for a server.
            Command::GoToDefinition => {
                return self.ask_at_cursor(PositionQuestion::Definition).or(cleared);
            }
            Command::ShowHover => return self.ask_at_cursor(PositionQuestion::Hover).or(cleared),
            Command::ShowDiagnosticFloat => return self.show_diagnostic_float().or(cleared),
            Command::NextDiagnostic => {
                return self.jump_diagnostic(DiagnosticJump::Next).or(cleared);
            }
            Command::PreviousDiagnostic => {
                return self.jump_diagnostic(DiagnosticJump::Previous).or(cleared);
            }
            Command::NextSourceAnnotation => {
                return self
                    .next_source_annotation()
                    .unwrap_or(Redraw::Skipped)
                    .or(cleared);
            }
            Command::PreviousSourceAnnotation => {
                return self
                    .previous_source_annotation()
                    .unwrap_or(Redraw::Skipped)
                    .or(cleared);
            }
            // The jump list of the focused window. Both steps read the recorded
            // positions and start no request of their own.
            Command::JumpBack => return self.jump(JumpDirection::Backward).or(cleared),
            Command::JumpForward => return self.jump(JumpDirection::Forward).or(cleared),
            // The motions that Vim records as jumps. Every other motion, and
            // every half-page and full-page move, records nothing. The same key
            // as the target of an operator moves inside one change, so
            // it records nothing either. See `docs/input-actions.md`.
            Command::MoveFirstLine
            | Command::MoveLastLine
            | Command::MoveMatchingBracket
            | Command::SearchNext
            | Command::SearchPrevious => {
                self.record_jump();
                return self
                    .apply_editing_command(command, count, register)
                    .or(cleared);
            }
            Command::EndSearch => return self.end_search().or(cleared),
            Command::ToggleFormatOnSave => return self.toggle_format_on_save().or(cleared),
            Command::RevealInFileTree => return self.reveal_active_file().or(cleared),
            // Insert-mode text entry. The Insert scope binds these four keys,
            // because none of them types a character.
            Command::InsertLineBreak => return self.insert_line_break().or(cleared),
            Command::DeleteCharacterBefore => return self.delete_character_before().or(cleared),
            Command::DeleteWordBefore => return self.delete_word_before().or(cleared),
            Command::InsertIndent => return self.insert_indent().or(cleared),
            _ => {}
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
}
