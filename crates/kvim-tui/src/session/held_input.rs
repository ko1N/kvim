//! The input that waits while a paste reads the system clipboard.
//!
//! Neovim blocks while it reads the clipboard, so a later key always acts after
//! the paste. kvim never blocks its event loop, so it holds the later input in
//! order and runs it after the paste (D-017). See `docs/clipboard.md`.

use std::collections::VecDeque;
use std::mem;
use std::num::NonZeroU32;

use kvim_input::{Command, CommandLineCommand};
use kvim_path::WorktreeRelativePath;
use kvim_terminal::{PasteText, TerminalEvent};

use super::{ClipboardActivity, ClipboardWork, MessageLevel, Redraw, RunState, Session};

/// The largest number of inputs that wait for one clipboard read.
///
/// The value is 4,096 key presses, which the user agreed (D-017). The Linux
/// terminal input buffer holds 4,096 bytes, and a held key gives only a few
/// hundred key presses before kvim stops the clipboard program.
pub(crate) const HELD_INPUTS_MAX: usize = 4_096;

/// The message of an input that the full queue ignores.
pub(crate) const HELD_INPUT_FULL_NOTE: &str =
    "the clipboard does not answer; kvim ignores further keys until the paste ends";

/// One input that waits for the paste before it.
#[derive(Debug)]
pub(super) enum HeldInput {
    /// One terminal event. A bracketed paste block is one event.
    Event(TerminalEvent),
    /// One command that the host resolved.
    Command {
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    },
    /// One decision of a host-owned key resolver.
    Dispatch(kvim_input::Dispatch<Command>),
    /// One run of literal text of the host.
    Literal(PasteText),
    /// One pasted block of the host.
    Paste(PasteText),
    /// One command line that the host parsed.
    CommandLine(CommandLineCommand),
    /// One file that the host opens.
    Open(WorktreeRelativePath),
}

/// The held inputs, in arrival order.
#[derive(Debug, Default)]
pub(super) struct InputHold {
    inputs: VecDeque<HeldInput>,
    /// Whether the editor already reported the full queue.
    full_reported: bool,
    /// Whether one held input runs now.
    replaying: bool,
}

impl Session {
    /// Reports whether a paste waits for the system clipboard.
    fn paste_waits(&self) -> bool {
        matches!(
            self.clipboard_activity,
            ClipboardActivity::Queued {
                work: ClipboardWork::Paste(_),
                ..
            } | ClipboardActivity::Running {
                work: ClipboardWork::Paste(_),
            }
        )
    }

    /// Reports whether new input must wait behind a paste.
    ///
    /// Input also waits while older input still waits, so no input overtakes
    /// another one.
    pub(super) fn holds_input(&self) -> bool {
        self.paste_waits() || !self.hold.inputs.is_empty()
    }

    /// Reports whether a held input runs now.
    ///
    /// A replayed input follows the one before it at once, so a pending
    /// clipboard write of the replay had no time to reach the clipboard.
    pub(super) const fn replays_input(&self) -> bool {
        self.hold.replaying
    }

    /// Holds one input behind the waiting paste.
    ///
    /// A full queue ignores the input and reports that once.
    pub(super) fn hold_input(&mut self, input: HeldInput) -> Redraw {
        if self.hold.inputs.len() < HELD_INPUTS_MAX {
            self.hold.inputs.push_back(input);
            return Redraw::Skipped;
        }
        if mem::replace(&mut self.hold.full_reported, true) {
            return Redraw::Skipped;
        }
        self.set_message(HELD_INPUT_FULL_NOTE, MessageLevel::Warning);
        self.note_redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Runs the oldest held input, and reports whether one ran.
    ///
    /// The driver calls this once after each pass that drained the outboxes, so
    /// a replayed input meets the same empty outboxes as a typed one. The call
    /// never recurses: the queue leaves the session while its input runs.
    #[must_use]
    pub(crate) fn run_held_input(&mut self) -> bool {
        if self.paste_waits() {
            return false;
        }
        let mut waiting = mem::take(&mut self.hold.inputs);
        let Some(input) = waiting.pop_front() else {
            self.hold.full_reported = false;
            return false;
        };
        if self.run == RunState::Finished {
            return false;
        }
        self.hold.replaying = true;
        let now = self.clock;
        match input {
            HeldInput::Event(event) => {
                let _ = self.handle_event(event, now);
            }
            HeldInput::Command {
                command,
                count,
                register,
            } => {
                let _ = self.apply_command(command, count, register, now);
            }
            HeldInput::Dispatch(dispatch) => {
                let _ = self.apply_semantic_dispatch(dispatch, now);
            }
            HeldInput::Literal(text) => {
                let _ = self.insert_literal(text.as_str(), now);
            }
            HeldInput::Paste(text) => {
                let _ = self.paste(&text, now);
            }
            HeldInput::CommandLine(command) => {
                let _ = self.run_command_line_command(command);
                let _ = self.settle(now);
            }
            HeldInput::Open(path) => {
                let _ = self.open(path);
                let _ = self.settle(now);
            }
        }
        self.hold.replaying = false;
        debug_assert!(
            self.hold.inputs.is_empty(),
            "no input arrives while a held input runs"
        );
        self.hold.inputs = waiting;
        self.note_redraw(Redraw::Needed);
        true
    }
}
