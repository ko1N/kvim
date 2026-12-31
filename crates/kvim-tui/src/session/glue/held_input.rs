//! The `impl Session` part of the held input: the entry points that other
//! files call, the wait that follows from the file and clipboard state, and the
//! replay of one held input through the public entry points.

use std::mem;

use crate::session::clipboard_ops::ClipboardActivity;
use crate::session::file_ops::BlockingFile;
use crate::session::file_ops::reload::ReloadOrigin;
use crate::session::file_ops::save::RunEnd;
use crate::session::held_input::{HeldInput, InputWait};
use crate::session::{
    AfterSave, ClipboardWork, PendingFile, Redraw, ReductionOutcome, RunState, SaveWait, Session,
};

impl Session {
    /// Reports whether any input waits in the queue.
    pub(in crate::session) fn has_held_input(&self) -> bool {
        !self.hold.is_empty()
    }

    /// Forgets every held input, as `Ctrl-C` does (D-023).
    pub(in crate::session) fn drop_held_input(&mut self) {
        self.hold.drop_all();
    }

    /// Returns the operation that new input waits for.
    ///
    /// The value follows from the pending state of each operation, so it cannot
    /// stay set after that operation ends.
    pub(in crate::session) fn input_wait(&self) -> Option<InputWait> {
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
    pub(in crate::session) fn holds_input(&self) -> bool {
        !self.asks_about_result() && (self.input_wait().is_some() || !self.hold.is_empty())
    }

    /// Reports whether a held input runs now.
    ///
    /// A replayed input follows the one before it at once, so a pending
    /// clipboard write of the replay had no time to reach the clipboard.
    pub(in crate::session) const fn replays_input(&self) -> bool {
        self.hold.replaying()
    }

    /// Holds one input behind the waiting operation.
    ///
    /// A full queue ignores the input and reports that once.
    pub(in crate::session) fn hold_input(&mut self, input: HeldInput) -> Redraw {
        let wait = self.input_wait();
        self.hold.push(
            input,
            wait,
            self.env.settings.files.max_file_bytes,
            &mut self.out,
        )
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
        let Some(replay) = self.hold.begin_replay() else {
            return false;
        };
        let (input, waiting) = (replay.input, replay.rest);
        if self.run == RunState::Finished {
            return false;
        }
        self.hold.start_replay();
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
        self.hold.finish_replay(waiting);
        // The caller of a held input got its answer before the input ran.
        self.publish_unreturned_request();
        self.note_redraw(Redraw::Needed);
        true
    }
}

#[cfg(test)]
#[path = "held_input_tests.rs"]
mod tests;
