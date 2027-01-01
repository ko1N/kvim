//! The command line of the session: the parse of one accepted line, the
//! expansion of its path, and the command that it runs.
//!
//! See `docs/input-actions.md` and `docs/files.md`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kvim_input::{Command, CommandLineCommand, expand_path};
use kvim_workspace::SaveIntent;

use super::Session;
use super::close::UnsavedChanges;
use super::file_ops::save::RunEnd;
use super::held_input::HeldInput;
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::completion::PathContext;
use crate::language::AfterSave;
use crate::session::messages::failure_text;

/// Where the path of one command line came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PathSyntax {
    /// The user typed it, so its forms expand.
    Typed,
    /// A host passed the command in a call, so the path names itself.
    Literal,
}

impl Session {
    /// Runs one parsed command-line command.
    #[doc(hidden)]
    pub fn run_command_line_command(&mut self, command: CommandLineCommand) -> Redraw {
        if self.holds_input() {
            return self.hold_input(HeldInput::CommandLine(command));
        }
        self.run_parsed_command_line(command, PathSyntax::Literal)
    }

    /// Runs one parsed command line.
    pub(super) fn run_command_line(&mut self, line: &str) -> Redraw {
        let command = match CommandLineCommand::parse(line) {
            Ok(command) => command,
            Err(error) => {
                self.set_message(error.to_string(), MessageLevel::Error);
                return Redraw::Needed;
            }
        };
        self.run_parsed_command_line(command, PathSyntax::Typed)
    }

    /// Returns the path that one command names, or reports the refusal.
    pub(super) fn command_path(
        &mut self,
        syntax: PathSyntax,
        given: &Path,
        verb: &str,
    ) -> Result<PathBuf, Redraw> {
        // The parser builds every path of a typed line from its text.
        let (PathSyntax::Typed, Some(typed)) = (syntax, given.to_str()) else {
            return Ok(given.to_path_buf());
        };
        let paths = self.path_context();
        expand_path(
            typed,
            paths.current.as_deref(),
            paths.home.as_deref(),
            paths.variable,
        )
        .map_err(|error| {
            self.set_message(failure_text(verb, error, typed), MessageLevel::Error);
            Redraw::Needed
        })
    }

    /// Returns the values that a typed path expands with.
    pub(super) fn path_context(&self) -> PathContext {
        let root = self.env.root.as_path().to_path_buf();
        let current = self
            .active_buffer()
            .path()
            .map(|path| path.strip_prefix(&root).unwrap_or(path).to_path_buf());
        PathContext {
            root,
            current,
            home: self.env.home_directory.clone(),
            variable: self.env.variables,
        }
    }

    /// Runs `:x`, which writes a modified buffer only and then acts as `:q`.
    fn exit_active(&mut self, intent: SaveIntent) -> Redraw {
        if self.active_buffer().is_modified() {
            return self.save_active(self.close_after_save(), intent);
        }
        self.close_window(UnsavedChanges::Protect)
    }

    fn run_parsed_command_line(
        &mut self,
        command: CommandLineCommand,
        syntax: PathSyntax,
    ) -> Redraw {
        match command {
            CommandLineCommand::Write => {
                return self.save_active(AfterSave::Stay, SaveIntent::Checked);
            }
            CommandLineCommand::WriteForce => {
                return self.save_active(AfterSave::Stay, SaveIntent::Force);
            }
            CommandLineCommand::WriteTo(path) => {
                return self.save_to(path, syntax, SaveIntent::Checked, AfterSave::Stay);
            }
            CommandLineCommand::WriteToForce(path) => {
                return self.save_to(path, syntax, SaveIntent::Force, AfterSave::Stay);
            }
            CommandLineCommand::WriteQuit => {
                return self.save_active(self.close_after_save(), SaveIntent::Checked);
            }
            CommandLineCommand::WriteQuitTo(path) => {
                let then = self.close_after_save();
                return self.save_to(path, syntax, SaveIntent::Checked, then);
            }
            CommandLineCommand::WriteQuitForce => {
                return self.save_active(self.close_after_save(), SaveIntent::Force);
            }
            CommandLineCommand::WriteQuitForceTo(path) => {
                let then = self.close_after_save();
                return self.save_to(path, syntax, SaveIntent::Force, then);
            }
            CommandLineCommand::Exit => return self.exit_active(SaveIntent::Checked),
            CommandLineCommand::ExitForce => return self.exit_active(SaveIntent::Force),
            CommandLineCommand::WriteAll => {
                return self.save_all_buffers(SaveIntent::Checked, RunEnd::Stay);
            }
            CommandLineCommand::WriteAllForce => {
                return self.save_all_buffers(SaveIntent::Force, RunEnd::Stay);
            }
            CommandLineCommand::WriteQuitAll => {
                return self.save_all_buffers(SaveIntent::Checked, RunEnd::Quit);
            }
            CommandLineCommand::Edit(typed) => return self.open_typed(typed, syntax),
            CommandLineCommand::Reload => return self.reload_active(UnsavedChanges::Protect),
            CommandLineCommand::ReloadDiscard => {
                return self.reload_active(UnsavedChanges::Discard);
            }
            CommandLineCommand::Recover => return self.recover_active(),
            CommandLineCommand::Log => return self.open_log(),
            CommandLineCommand::Diagnostics => return self.open_diagnostics(),
            CommandLineCommand::Quit => return self.close_window(UnsavedChanges::Protect),
            CommandLineCommand::QuitDiscard => {
                return self.close_window(UnsavedChanges::Discard);
            }
            CommandLineCommand::QuitAll => return self.quit_all(UnsavedChanges::Protect),
            CommandLineCommand::QuitAllDiscard => return self.quit_all(UnsavedChanges::Discard),
            CommandLineCommand::GoToLine(line) => {
                // `:<number>` is a jump, so the line under the command line
                // joins the list before the cursor leaves it.
                self.record_jump();
                if self.buffer().is_large() {
                    // The line can lie outside the pinned pages or behind the
                    // loaded part, so the jump runs as the command `<line>G`:
                    // on a worker when it must, and behind the load.
                    return self
                        .apply_editing_command(Command::MoveLastLine, Some(line), None)
                        .or(Redraw::Needed);
                }
                let target = usize::try_from(line.get()).unwrap_or(usize::MAX);
                self.place_cursor(target - 1, 0);
            }
        }
        Redraw::Needed
    }
}

/// The lookup of a session whose host passed none, which names no variable.
pub(super) fn no_variable(_name: &str) -> Option<OsString> {
    None
}

#[cfg(test)]
#[path = "command_line_tests.rs"]
mod tests;
