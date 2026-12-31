//! The clipboard work of the session: the write of a yank, the read of a
//! paste, and the paste that waits for its read.
//!
//! No clipboard command runs on the event loop. See `docs/clipboard.md`.

use std::mem;
use std::num::NonZeroU32;

use kvim_clipboard::{ClipboardFailure, ClipboardNotice, ClipboardRead};
use kvim_editor::{AutoIndent, EditingState, RegisterValue, WindowState};
use kvim_input::Command;
use kvim_runtime::{ProcessOutput, ProcessRequest};
use kvim_workspace::BufferId;

use super::Session;
use super::messages::MessageLevel;
use super::types::Redraw;
use crate::clipboard::{ClipboardAccess, ClipboardStep, SessionClipboard, register_value};
use crate::language::Origin;

/// The system clipboard of one session: its boundary, its policy, and the
/// operation that runs now.
#[derive(Debug)]
pub(super) struct ClipboardState {
    /// The system clipboard boundary that the composition root selected.
    pub(super) system: SessionClipboard,
    /// The policy that the host granted for the system clipboard.
    pub(super) access: ClipboardAccess,
    /// The clipboard operation that runs now, and how far it progressed.
    pub(super) activity: ClipboardActivity,
    /// The unnamed-register revision that the system clipboard already holds.
    ///
    /// The revision counts every register write, so one comparison covers every
    /// yank, delete, and change without a text comparison. See
    /// `docs/clipboard.md`.
    pub(super) revision: u64,
}

impl Default for ClipboardState {
    fn default() -> Self {
        Self {
            system: SessionClipboard::default(),
            access: ClipboardAccess::None,
            activity: ClipboardActivity::Idle,
            revision: 0,
        }
    }
}

/// The system clipboard operation that the editor waits for.
///
/// The session runs one clipboard operation at a time. A newer operation
/// resolves the operation that it displaces, so a deferred paste can never
/// wait for a result that no longer arrives.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "one clipboard operation holds one value that moves once, so the size gap costs one copy"
)]
pub(super) enum ClipboardWork {
    /// The system clipboard receives this unnamed-register value.
    Copy(RegisterValue),
    /// This paste runs after the system clipboard read resolves.
    Paste(PendingPaste),
}

/// One paste that a key named.
#[derive(Debug)]
pub(super) struct PendingPaste {
    /// The paste command that the key named.
    pub(super) command: Command,
    /// The count that the key named.
    pub(super) count: Option<NonZeroU32>,
    /// The register that the key named, which is always the unnamed one.
    ///
    /// A paste that names another register reads that register directly and
    /// starts no clipboard work, so only `None` and `"` arrive here.
    pub(super) register: Option<char>,
    /// Where the paste lands, or `None` while the file sidebar holds the keys.
    pub(super) target: Option<PasteTarget>,
}

/// The place and the editing state of one paste at the moment of its key.
///
/// The paste lands there, also when a background answer moved the focus or the
/// cursor while the clipboard read ran (D-017).
#[derive(Debug)]
pub(super) struct PasteTarget {
    origin: Origin,
    view: WindowState,
    editing: EditingState,
}

/// How far the pending system clipboard operation has progressed.
///
/// A command exists only while an operation holds it, and an operation waits
/// for an output only after the event loop took that command. The variants
/// carry the command and the operation together, so neither half can exist
/// without the other. Every transition below is a method, so no caller writes
/// the progression by hand.
#[derive(Debug)]
pub(super) enum ClipboardActivity {
    /// No clipboard operation runs.
    Idle,
    /// One operation waits for the event loop to take its command.
    Queued {
        /// The command that the bounded process service must run.
        request: ProcessRequest,
        /// The operation that the output of that command finishes.
        work: ClipboardWork,
    },
    /// One operation waits for the output of the command that it handed over.
    Running {
        /// The operation that the output finishes.
        work: ClipboardWork,
    },
}

impl ClipboardActivity {
    /// Holds one operation until the event loop takes its command.
    fn queue(&mut self, request: ProcessRequest, work: ClipboardWork) {
        *self = Self::Queued { request, work };
    }

    /// Hands the queued command over and waits for its output.
    ///
    /// Returns the command exactly once, because the operation leaves the
    /// queued state with it.
    fn dispatch(&mut self) -> Option<ProcessRequest> {
        match mem::replace(self, Self::Idle) {
            Self::Queued { request, work } => {
                *self = Self::Running { work };
                Some(request)
            }
            // A running operation already handed its command over.
            Self::Running { work } => {
                *self = Self::Running { work };
                None
            }
            Self::Idle => None,
        }
    }

    /// Ends the activity and returns the operation that it held.
    ///
    /// A queued command that no one took never runs, which is exactly what a
    /// displaced operation needs.
    pub(super) fn finish(&mut self) -> Option<ClipboardWork> {
        match mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Queued { work, .. } | Self::Running { work } => Some(work),
        }
    }
}

impl Session {
    /// Takes the clipboard command that the bounded process service must run.
    ///
    /// The event loop never runs a clipboard command itself, so the command
    /// leaves the session as a request and returns as one output. See
    /// `docs/responsiveness.md`.
    pub fn take_clipboard_request(&mut self) -> Option<ProcessRequest> {
        self.clipboard.activity.dispatch()
    }

    /// Applies the output of one clipboard command.
    ///
    /// A refused submission and a failed command both reach this entry point as
    /// a typed failure. A failed write keeps the unnamed register, and a failed
    /// read falls back to it, so no clipboard failure loses editor data. See
    /// `docs/clipboard.md`.
    #[must_use]
    pub fn apply_clipboard_result(
        &mut self,
        output: Result<ProcessOutput, ClipboardFailure>,
    ) -> Redraw {
        let Some(work) = self.clipboard.activity.finish() else {
            // A newer operation displaced this one, so its output is obsolete.
            return Redraw::Skipped;
        };
        match work {
            ClipboardWork::Copy(value) => {
                let notice = self.clipboard.system.finish_copy(&value, output);
                self.report_clipboard(notice)
            }
            ClipboardWork::Paste(paste) => {
                let read = self.clipboard.system.finish_read(output);
                let pasted = self.publish_paste(paste, read);
                // The held input after the paste must find a new register value
                // already queued for the system clipboard.
                self.reconcile_clipboard().or(pasted)
            }
        }
    }

    /// Mirrors a new unnamed-register value into the system clipboard.
    ///
    /// A yank, a delete, and a change all write the unnamed register, so the
    /// register revision alone reports every value that the system clipboard
    /// must receive. See `docs/clipboard.md`.
    pub(super) fn reconcile_clipboard(&mut self) -> Redraw {
        if self.registers.revision() == self.clipboard.revision {
            return Redraw::Skipped;
        }
        let redraw = match self.registers.unnamed().cloned() {
            Some(value) => self.start_clipboard(ClipboardWork::Copy(value)),
            None => Redraw::Skipped,
        };
        // A displaced paste can write the register again with the value that it
        // read from the system clipboard, and that value needs no write back.
        self.clipboard.revision = self.registers.revision();
        redraw
    }

    /// Starts one clipboard operation and resolves the one it displaces.
    pub(super) fn start_clipboard(&mut self, work: ClipboardWork) -> Redraw {
        match work {
            ClipboardWork::Copy(value) => {
                let displaced = self.abandon_clipboard();
                let started = match self.clipboard.system.copy(&value) {
                    ClipboardStep::Done(notice) => self.report_clipboard(notice),
                    ClipboardStep::Waiting(request) => {
                        self.defer_clipboard(request, ClipboardWork::Copy(value))
                    }
                };
                started.or(displaced)
            }
            // The boundary reads nothing while the newest value of kvim is not
            // proven to be in the system clipboard. Such a paste finishes at
            // once from the register and displaces no write.
            ClipboardWork::Paste(paste) => match self.clipboard.system.read() {
                ClipboardStep::Done(read) => self.publish_paste(paste, read),
                ClipboardStep::Waiting(request) => {
                    let displaced = self.abandon_clipboard();
                    self.defer_clipboard(request, ClipboardWork::Paste(paste))
                        .or(displaced)
                }
            },
        }
    }

    /// Holds one operation until the bounded process service returns its output.
    fn defer_clipboard(&mut self, request: ProcessRequest, work: ClipboardWork) -> Redraw {
        self.clipboard.activity.queue(request, work);
        Redraw::Skipped
    }

    /// Resolves the pending clipboard operation from internal state alone.
    fn abandon_clipboard(&mut self) -> Redraw {
        match self.clipboard.activity.finish() {
            // The unnamed register still holds the value, so a dropped write
            // loses nothing.
            None | Some(ClipboardWork::Copy(_)) => Redraw::Skipped,
            Some(ClipboardWork::Paste(paste)) => {
                self.publish_paste(paste, ClipboardRead::Fallback(None))
            }
        }
    }

    /// Records where the paste of the current key lands.
    pub(super) fn paste_target(&self) -> Option<PasteTarget> {
        // The file sidebar owns every key while it holds the focus.
        if self.sidebar_has_focus() {
            return None;
        }
        let window = self.windows.focused_window();
        Some(PasteTarget {
            origin: Origin {
                buffer: self.active(),
                window,
                revision: self.active_buffer().text().revision(),
            },
            view: self.windows.state(window)?,
            editing: self.editing.clone(),
        })
    }

    /// Reports whether one resolved name selects a register beside the unnamed one.
    ///
    /// `None` and `"` both name the unnamed register, which the system
    /// clipboard mirrors. Every other name belongs to the editor alone, so a
    /// paste from it needs no clipboard read. See `docs/clipboard.md`.
    pub(super) const fn names_another_register(register: Option<char>) -> bool {
        !matches!(register, None | Some('"'))
    }

    /// Applies one paste over the register value that the read resolved.
    ///
    /// A value from the system clipboard becomes the unnamed register first, so
    /// an external copy pastes exactly like a kvim yank.
    fn publish_paste(&mut self, paste: PendingPaste, read: ClipboardRead) -> Redraw {
        let PendingPaste {
            command,
            count,
            register,
            target,
        } = paste;
        let buffer = target
            .as_ref()
            .map_or(self.active(), |target| target.origin.buffer);
        let notice = match read {
            ClipboardRead::Value(value) => {
                if self.buffers.get(buffer).is_some() {
                    self.registers.set_unnamed(register_value(value));
                    // The value came from the system clipboard, so it needs no
                    // write back.
                    self.clipboard.revision = self.registers.revision();
                }
                None
            }
            // A failed read falls back to the internal register, so a paste
            // always works.
            ClipboardRead::Fallback(notice) => notice,
        };
        let Some(target) = target else {
            return self.report_clipboard(notice);
        };
        let applied = self.paste_at(target, command, count, register);
        applied.or(self.report_clipboard(notice))
    }

    /// Applies one paste at the place of its key.
    ///
    /// A text change under the paste, such as a reload or a format, moves the
    /// recorded position. The paste then lands at the cursor that the window
    /// holds now, and it is dropped when the window left that buffer.
    fn paste_at(
        &mut self,
        target: PasteTarget,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    ) -> Redraw {
        let PasteTarget {
            origin,
            view,
            mut editing,
        } = target;
        let Some(file) = self.buffers.get(origin.buffer) else {
            return Redraw::Skipped;
        };
        let unchanged = file.text().revision() == origin.revision;
        let window =
            (self.windows.buffer(origin.window) == Some(origin.buffer)).then_some(origin.window);
        let mut state = match window.and_then(|window| self.windows.state(window)) {
            Some(current) if unchanged => view.resized(
                current.viewport().height_rows(),
                current.viewport().width_cells(),
            ),
            Some(current) => current,
            None if unchanged => view,
            None => return Redraw::Skipped,
        };
        let outcome = self.edit_buffer(
            origin.buffer,
            window,
            &mut editing,
            &mut state,
            |editing, context, window| {
                editing.apply_indented_with_register(
                    context,
                    window,
                    command,
                    count,
                    AutoIndent::PreviousLine,
                    register,
                )
            },
        );
        if window == Some(self.windows.focused_window()) {
            self.editing = editing;
            self.sync_context();
        }
        self.report(outcome)
    }

    /// Reports one clipboard notice on the message line.
    ///
    /// Every notice describes a clipboard that did not receive or return the
    /// value. The editor register still holds it, so the level stays a warning.
    fn report_clipboard(&mut self, notice: Option<ClipboardNotice>) -> Redraw {
        let Some(notice) = notice else {
            return Redraw::Skipped;
        };
        self.set_message(notice.to_string(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports whether a waiting paste lands in this buffer.
    pub(super) fn paste_targets(&self, buffer: BufferId) -> bool {
        match &self.clipboard.activity {
            ClipboardActivity::Queued {
                work: ClipboardWork::Paste(paste),
                ..
            }
            | ClipboardActivity::Running {
                work: ClipboardWork::Paste(paste),
            } => paste
                .target
                .as_ref()
                .is_some_and(|target| target.origin.buffer == buffer),
            ClipboardActivity::Idle
            | ClipboardActivity::Queued { .. }
            | ClipboardActivity::Running { .. } => false,
        }
    }
}

#[cfg(test)]
#[path = "clipboard_ops_tests.rs"]
mod tests;
