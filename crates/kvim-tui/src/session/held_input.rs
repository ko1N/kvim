//! The input that waits for a paste or for a file operation.
//!
//! Neovim blocks while it reads the clipboard, loads a file, or writes one, so a
//! later key always acts after that operation. kvim never blocks its event loop,
//! so it holds the later input in order and runs it after the operation (D-017).
//! See `docs/input-actions.md`.

use std::collections::VecDeque;
use std::mem;
use std::num::NonZeroU32;

use kvim_input::{Command, CommandLineCommand};
use kvim_terminal::{PasteText, TerminalEvent};
use kvim_workspace::FilePath;

use super::clipboard_ops::ClipboardActivity;
use super::file_ops::BlockingFile;
use super::file_ops::reload::ReloadOrigin;
use super::file_ops::save::RunEnd;
use super::{
    AfterSave, ClipboardWork, MessageLevel, PendingFile, Redraw, ReductionOutcome, RunState,
    SaveWait, Session,
};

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
    fn paste_bytes(&self) -> u64 {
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
    /// The sum never passes the byte limit of one file, because more text than
    /// one buffer holds can never land (D-017).
    paste_bytes: u64,
    /// Whether the editor already reported the full queue.
    full_reported: bool,
    /// Whether one held input runs now.
    replaying: bool,
}

impl Session {
    /// Reports whether any input waits in the queue.
    pub(super) fn has_held_input(&self) -> bool {
        !self.hold.inputs.is_empty()
    }

    /// Forgets every held input, as `Ctrl-C` does (D-023).
    pub(super) fn drop_held_input(&mut self) {
        self.hold.inputs.clear();
        self.hold.paste_bytes = 0;
        self.hold.full_reported = false;
    }

    /// Returns the operation that new input waits for.
    ///
    /// The value follows from the pending state of each operation, so it cannot
    /// stay set after that operation ends.
    pub(super) fn input_wait(&self) -> Option<InputWait> {
        if matches!(
            self.clipboard.activity,
            ClipboardActivity::Queued {
                work: ClipboardWork::Paste(_),
                ..
            } | ClipboardActivity::Running {
                work: ClipboardWork::Paste(_),
            }
        ) {
            return Some(InputWait::ClipboardPaste);
        }
        // The read of a `:q!` discard can wait behind another file operation.
        if !self.files.discards.is_empty() {
            return Some(InputWait::FileLoad);
        }
        match &self.files.waiting.blocking {
            Some(BlockingFile::TreeChange { .. }) => return Some(InputWait::TreeChange),
            Some(BlockingFile::Open { .. } | BlockingFile::Reload { .. }) => {
                return Some(InputWait::FileLoad);
            }
            Some(
                BlockingFile::CloseSave { .. }
                | BlockingFile::CloseWindow { .. }
                | BlockingFile::QuitAll { .. }
                | BlockingFile::RemoveBuffer { .. },
            ) => return Some(InputWait::ClosingSave),
            // A plain write makes no input wait.
            None if self.files.waiting.write_quits() => return Some(InputWait::ClosingSave),
            None => {}
        }
        let save = match self.files.activity.pending() {
            Some(PendingFile::TreeChange {
                wait: SaveWait::Attached,
                ..
            }) => return Some(InputWait::TreeChange),
            Some(PendingFile::TreeChange { .. }) => None,
            Some(
                PendingFile::Open { .. }
                | PendingFile::InitialOpen { .. }
                | PendingFile::Reload {
                    origin: ReloadOrigin::Command | ReloadOrigin::Discard,
                    ..
                },
            ) => return Some(InputWait::FileLoad),
            Some(PendingFile::Save { run: Some(run), .. }) if run.end == RunEnd::Quit => {
                return Some(InputWait::ClosingSave);
            }
            Some(PendingFile::Save { then, .. }) => Some(*then),
            // A background check, and a file that the host presents, make no
            // input wait.
            Some(
                PendingFile::Reload { .. }
                | PendingFile::SourceChangeOpen { .. }
                | PendingFile::SourceChangeReload { .. }
                | PendingFile::SourcePresentation(_),
            )
            | None => None,
        };
        // A format can run beside a file operation, so both name their step.
        [save, self.save_behind_format().map(|(_, save)| save.then)]
            .into_iter()
            .any(|then| matches!(then, Some(AfterSave::CloseWindow(_))))
            .then_some(InputWait::ClosingSave)
    }

    /// Reports whether new input must wait.
    ///
    /// Input also waits while older input still waits, so no input overtakes
    /// another one. A question that follows a file operation is the one
    /// exception. It takes the new keys, which the user pressed to answer it,
    /// and the older input stays behind it.
    pub(super) fn holds_input(&self) -> bool {
        !self.asks_about_result() && (self.input_wait().is_some() || !self.hold.inputs.is_empty())
    }

    /// Reports whether a held input runs now.
    ///
    /// A replayed input follows the one before it at once, so a pending
    /// clipboard write of the replay had no time to reach the clipboard.
    pub(super) const fn replays_input(&self) -> bool {
        self.hold.replaying
    }

    /// Holds one input behind the waiting operation.
    ///
    /// A full queue ignores the input and reports that once.
    pub(super) fn hold_input(&mut self, input: HeldInput) -> Redraw {
        let bytes = input.paste_bytes();
        let sum = self.hold.paste_bytes.saturating_add(bytes);
        if self.hold.inputs.len() < HELD_INPUTS_MAX && sum <= self.env.settings.files.max_file_bytes
        {
            self.hold.paste_bytes = sum;
            self.hold.inputs.push_back(input);
            return Redraw::Skipped;
        }
        if mem::replace(&mut self.hold.full_reported, true) {
            return Redraw::Skipped;
        }
        let note = match self.input_wait() {
            Some(InputWait::FileLoad | InputWait::ClosingSave | InputWait::TreeChange) => {
                HELD_FILE_FULL_NOTE
            }
            Some(InputWait::ClipboardPaste) | None => HELD_INPUT_FULL_NOTE,
        };
        self.set_message(note, MessageLevel::Warning);
        self.note_redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Publishes the request of an input whose caller got no reduction.
    ///
    /// A reduction takes its outcome with it, so a request that is still here
    /// reached no caller: the input was a key of the internal resolver, a held
    /// input that ran later, a parsed command line, or the end of a save that a
    /// close waited for. The owner of the editor calls this after each such
    /// input, and the host reads the request as one event. See
    /// `docs/embedding.md`.
    pub(crate) fn publish_unreturned_request(&mut self) {
        if let ReductionOutcome::Request(request) =
            mem::replace(&mut self.out.reduction.outcome, ReductionOutcome::Applied)
        {
            self.out.reduction.events.note_request(request);
        }
    }

    /// Runs the oldest held input, and reports whether one ran.
    ///
    /// The driver calls this once after each pass that drained the outboxes, so
    /// a replayed input meets the same empty outboxes as a typed one. The call
    /// never recurses: the queue leaves the session while its input runs.
    #[must_use]
    pub(crate) fn run_held_input(&mut self) -> bool {
        // Input that was read before the question never answers it.
        if self.asks_about_result() || self.input_wait().is_some() {
            return false;
        }
        let mut waiting = mem::take(&mut self.hold.inputs);
        let Some(input) = waiting.pop_front() else {
            self.hold.full_reported = false;
            return false;
        };
        self.hold.paste_bytes = self.hold.paste_bytes.saturating_sub(input.paste_bytes());
        if self.run == RunState::Finished {
            return false;
        }
        self.hold.replaying = true;
        let now = self.out.clock;
        match input {
            HeldInput::Event(event) => {
                let _ = self.handle_event(event, now);
            }
            HeldInput::Command {
                command,
                count,
                register,
            } => {
                let reduction = self.apply_command(command, count, register, now);
                self.out.reduction.outcome = reduction.outcome;
            }
            HeldInput::Dispatch(dispatch) => {
                let reduction = self.apply_semantic_dispatch(dispatch, now);
                self.out.reduction.outcome = reduction.outcome;
            }
            HeldInput::Literal(text) => {
                let reduction = self.insert_literal(text.as_str(), now);
                self.out.reduction.outcome = reduction.outcome;
            }
            HeldInput::Paste(text) => {
                let reduction = self.paste(&text, now);
                self.out.reduction.outcome = reduction.outcome;
            }
            HeldInput::CommandLine(command) => {
                let _ = self.run_command_line_command(command);
                let _ = self.settle(now);
            }
            HeldInput::Open(path) => {
                let _ = self.open_now(path, None);
                let _ = self.settle(now);
            }
        }
        self.hold.replaying = false;
        // The caller of a held input got its answer before the input ran.
        self.publish_unreturned_request();
        debug_assert!(
            self.hold.inputs.is_empty(),
            "no input arrives while a held input runs"
        );
        self.hold.inputs = waiting;
        self.note_redraw(Redraw::Needed);
        true
    }
}

#[cfg(test)]
#[path = "held_input_tests.rs"]
mod tests;
