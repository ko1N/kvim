//! The input that waits for a paste or for a file operation.
//!
//! Neovim blocks while it reads the clipboard, loads a file, or writes one, so a
//! later key always acts after that operation. kvim never blocks its event loop,
//! so it holds the later input in order and runs it after the operation (D-017).
//! See `docs/input-actions.md`.
//!
//! [`InputHold`] owns the queue. Whether an operation makes input wait follows
//! from the state of the file operations, the clipboard, and the questions, so
//! the coordinator computes that fact and passes it in as a value.

use std::collections::VecDeque;
use std::mem;
use std::num::NonZeroU32;

use kvim_input::{Command, CommandLineCommand};
use kvim_terminal::{PasteText, TerminalEvent};
use kvim_workspace::FilePath;

use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::Redraw;

/// The largest number of held inputs.
///
/// The value is 16,380, the typeahead of Neovim (4 * 0xfff). One input is at
/// least one byte, so kvim never holds less than Neovim does (D-017).
pub(crate) const HELD_INPUTS_MAX: usize = 16_380;

/// The message of an input that the full queue ignores behind a paste.
pub(crate) const HELD_INPUT_FULL_NOTE: &str =
    "the clipboard does not answer; kvim ignores further keys until the paste ends";

/// The message of an input that the full queue ignores behind a file operation.
pub(crate) const HELD_FILE_FULL_NOTE: &str =
    "the file operation is not finished; kvim ignores further keys until it ends";

/// The message of an input that the full queue ignores behind a far command.
pub(crate) const HELD_FAR_FULL_NOTE: &str =
    "the command is not finished; kvim ignores further keys until it ends";

/// The operation that new input waits for (D-017).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InputWait {
    /// A paste reads the system clipboard.
    ClipboardPaste,
    /// A file that the user opened or reads again loads.
    FileLoad,
    /// A save that closes a window or the editor, or a close or a quit that
    /// waits for a save.
    ClosingSave,
    /// A change of the file tree runs, or waits for an earlier operation.
    TreeChange,
    /// A command runs on a worker over text that is not resident.
    FarCommand,
    /// A worker replays the recovered changes of a large file.
    Restore,
}

/// One input that waits for the operation before it.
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
    Open(FilePath),
}

impl HeldInput {
    /// Returns the bytes of the pasted or literal text that the input carries.
    pub(super) fn paste_bytes(&self) -> u64 {
        match self {
            Self::Event(TerminalEvent::Paste(text)) | Self::Literal(text) | Self::Paste(text) => {
                text.as_str().len() as u64
            }
            _ => 0,
        }
    }
}

/// The held inputs, in arrival order.
#[derive(Debug, Default)]
pub(super) struct InputHold {
    inputs: VecDeque<HeldInput>,
    /// The sum of the bytes of the held pastes and literals.
    ///
    /// The sum never passes the large-file threshold, the bound of one text in
    /// memory (D-017, D-046).
    pub(super) paste_bytes: u64,
    /// Whether the editor already reported the full queue.
    full_reported: bool,
    /// Whether one held input runs now.
    replaying: bool,
}

/// The oldest held input and the inputs behind it, while the oldest one runs.
///
/// The queue leaves the hold while its input runs, so an input that arrives
/// meanwhile meets an empty hold and never queues behind the replay.
#[derive(Debug)]
pub(super) struct Replay {
    /// The input that runs now.
    pub(super) input: HeldInput,
    /// The inputs that still wait, in arrival order.
    pub(super) rest: VecDeque<HeldInput>,
}

impl InputHold {
    /// Reports whether any input waits in the queue.
    pub(super) fn is_empty(&self) -> bool {
        self.inputs.is_empty()
    }

    /// Forgets every held input, as `Ctrl-C` does (D-023).
    pub(super) fn drop_all(&mut self) {
        self.inputs.clear();
        self.paste_bytes = 0;
        self.full_reported = false;
    }

    /// Reports whether a held input runs now.
    ///
    /// A replayed input follows the one before it at once, so a pending
    /// clipboard write of the replay had no time to reach the clipboard.
    pub(super) const fn replaying(&self) -> bool {
        self.replaying
    }

    /// Holds one input behind the waiting operation.
    ///
    /// `wait` names the operation that the input waits for, and `max_bytes` is
    /// the large-file threshold. A full queue ignores the input and reports
    /// that once on the message line.
    pub(super) fn push(
        &mut self,
        input: HeldInput,
        wait: Option<InputWait>,
        max_bytes: u64,
        out: &mut Sinks,
    ) -> Redraw {
        let bytes = input.paste_bytes();
        let sum = self.paste_bytes.saturating_add(bytes);
        if self.inputs.len() < HELD_INPUTS_MAX && sum <= max_bytes {
            self.paste_bytes = sum;
            self.inputs.push_back(input);
            return Redraw::Skipped;
        }
        if mem::replace(&mut self.full_reported, true) {
            return Redraw::Skipped;
        }
        let note = match wait {
            Some(InputWait::FileLoad | InputWait::ClosingSave | InputWait::TreeChange) => {
                HELD_FILE_FULL_NOTE
            }
            Some(InputWait::FarCommand | InputWait::Restore) => HELD_FAR_FULL_NOTE,
            Some(InputWait::ClipboardPaste) | None => HELD_INPUT_FULL_NOTE,
        };
        out.message(note, MessageLevel::Warning);
        out.redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Takes the oldest held input out, with the queue behind it.
    ///
    /// An empty queue forgets that it reported itself full and returns `None`.
    pub(super) fn begin_replay(&mut self) -> Option<Replay> {
        let mut rest = mem::take(&mut self.inputs);
        let Some(input) = rest.pop_front() else {
            self.full_reported = false;
            return None;
        };
        self.paste_bytes = self.paste_bytes.saturating_sub(input.paste_bytes());
        Some(Replay { input, rest })
    }

    /// Marks that one held input runs now.
    pub(super) fn start_replay(&mut self) {
        self.replaying = true;
    }

    /// Ends the replay of one input and puts the inputs behind it back.
    pub(super) fn finish_replay(&mut self, rest: VecDeque<HeldInput>) {
        self.replaying = false;
        debug_assert!(
            self.inputs.is_empty(),
            "no input arrives while a held input runs"
        );
        self.inputs = rest;
    }
}

#[cfg(test)]
#[path = "held_input_tests.rs"]
mod tests;
