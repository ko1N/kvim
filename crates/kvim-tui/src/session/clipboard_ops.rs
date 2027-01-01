//! The clipboard work of the session: the write of a yank, the read of a
//! paste, and the paste that waits for its read.
//!
//! No clipboard command runs on the event loop. See `docs/clipboard.md`.

use std::mem;
use std::num::NonZeroU32;

use kvim_clipboard::{ClipboardFailure, ClipboardNotice, ClipboardRead};
use kvim_editor::{EditingState, RegisterValue, Registers, WindowState};
use kvim_input::Command;
use kvim_runtime::{ProcessOutput, ProcessRequest};
use kvim_workspace::{BufferId, Buffers};

use super::effect::{Effects, Step};
use super::messages::MessageLevel;
use super::out::Sinks;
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
    /// The buffer, the window, and the text revision of the key.
    pub(super) origin: Origin,
    /// The window state at the moment of the key.
    pub(super) view: WindowState,
    /// The editing state at the moment of the key.
    pub(super) editing: EditingState,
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
        request: Box<ProcessRequest>,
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
    pub(super) fn queue(&mut self, request: Box<ProcessRequest>, work: ClipboardWork) {
        *self = Self::Queued { request, work };
    }

    /// Hands the queued command over and waits for its output.
    ///
    /// Returns the command exactly once, because the operation leaves the
    /// queued state with it.
    pub(super) fn dispatch(&mut self) -> Option<ProcessRequest> {
        match mem::replace(self, Self::Idle) {
            Self::Queued { request, work } => {
                *self = Self::Running { work };
                Some(*request)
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

/// What the clipboard unit needs from the session for one call.
pub(super) struct ClipboardCx<'a> {
    /// The registers whose unnamed value the system clipboard mirrors.
    pub(super) registers: &'a mut Registers,
    /// The buffers that a paste can land in.
    pub(super) buffers: &'a Buffers,
    /// The active buffer, where a paste without a target would land.
    pub(super) active: BufferId,
    /// The message line and the reduction outcome.
    pub(super) out: &'a mut Sinks,
}

/// What the clipboard unit asks the coordinator to change.
#[derive(Debug)]
#[must_use]
#[expect(
    clippy::large_enum_variant,
    reason = "one effect moves once, so the size gap costs one copy"
)]
pub(super) enum ClipboardEffect {
    /// Apply one paste through the edit transaction, then report the notice.
    Paste {
        /// Where the paste lands.
        target: PasteTarget,
        /// The paste command that the key named.
        command: Command,
        /// The count that the key named.
        count: Option<NonZeroU32>,
        /// The register that the key named.
        register: Option<char>,
        /// The notice that follows the paste.
        notice: Option<ClipboardNotice>,
    },
    /// Report one notice after the effects before it.
    Notice(Option<ClipboardNotice>),
}

impl ClipboardState {
    /// Takes the clipboard command that the bounded process service must run.
    pub(super) fn take_request(&mut self) -> Option<ProcessRequest> {
        self.activity.dispatch()
    }

    /// Applies the output of one clipboard command.
    ///
    /// The result is obsolete when a newer operation displaced this one.
    pub(super) fn apply_result(
        &mut self,
        output: Result<ProcessOutput, ClipboardFailure>,
        cx: &mut ClipboardCx<'_>,
    ) -> Step<ClipboardEffect> {
        let Some(work) = self.activity.finish() else {
            return Step::done(Redraw::Skipped);
        };
        match work {
            ClipboardWork::Copy(value) => {
                let notice = self.system.finish_copy(&value, output);
                Step::done(Self::report(cx.out, notice))
            }
            ClipboardWork::Paste(paste) => {
                let read = self.system.finish_read(output);
                self.publish_paste(paste, read, cx)
            }
        }
    }

    /// Mirrors a new unnamed-register value into the system clipboard.
    ///
    /// A yank, a delete, and a change all write the unnamed register, so the
    /// register revision alone reports every value that the system clipboard
    /// must receive. See `docs/clipboard.md`.
    pub(super) fn reconcile(&mut self, cx: &mut ClipboardCx<'_>) -> Step<ClipboardEffect> {
        if cx.registers.revision() == self.revision {
            return Step::done(Redraw::Skipped);
        }
        let step = match cx.registers.unnamed().cloned() {
            Some(value) => self.start(ClipboardWork::Copy(value), cx),
            None => Step::done(Redraw::Skipped),
        };
        // A displaced paste can write the register again with the value that it
        // read from the system clipboard, and that value needs no write back.
        self.revision = cx.registers.revision();
        step
    }

    /// Starts one clipboard operation and resolves the one it displaces.
    pub(super) fn start(
        &mut self,
        work: ClipboardWork,
        cx: &mut ClipboardCx<'_>,
    ) -> Step<ClipboardEffect> {
        match work {
            ClipboardWork::Copy(value) => {
                let mut step = self.abandon(cx);
                match self.system.copy(&value) {
                    ClipboardStep::Done(notice) => {
                        // A displaced paste applies before this report.
                        if step.effects.is_empty() {
                            step.redraw = Self::report(cx.out, notice).or(step.redraw);
                        } else {
                            step.effects.push(ClipboardEffect::Notice(notice));
                        }
                    }
                    ClipboardStep::Waiting(request) => {
                        self.activity.queue(request, ClipboardWork::Copy(value));
                    }
                }
                step
            }
            // The boundary reads nothing while the newest value of kvim is not
            // proven to be in the system clipboard. Such a paste finishes at
            // once from the register and displaces no write.
            ClipboardWork::Paste(paste) => match self.system.read() {
                ClipboardStep::Done(read) => self.publish_paste(paste, read, cx),
                ClipboardStep::Waiting(request) => {
                    let step = self.abandon(cx);
                    self.activity.queue(request, ClipboardWork::Paste(paste));
                    step
                }
            },
        }
    }

    /// Resolves the pending clipboard operation from internal state alone.
    pub(super) fn abandon(&mut self, cx: &mut ClipboardCx<'_>) -> Step<ClipboardEffect> {
        match self.activity.finish() {
            // The unnamed register still holds the value, so a dropped write
            // loses nothing.
            None | Some(ClipboardWork::Copy(_)) => Step::done(Redraw::Skipped),
            Some(ClipboardWork::Paste(paste)) => {
                self.publish_paste(paste, ClipboardRead::Fallback(None), cx)
            }
        }
    }

    /// Reports whether one resolved name selects a register beside the unnamed one.
    ///
    /// `None` and `"` both name the unnamed register, which the system
    /// clipboard mirrors. Every other name belongs to the editor alone, so a
    /// paste from it needs no clipboard read. See `docs/clipboard.md`.
    pub(super) const fn names_another_register(register: Option<char>) -> bool {
        !matches!(register, None | Some('"'))
    }

    /// Resolves one paste over the register value that the read resolved.
    ///
    /// A value from the system clipboard becomes the unnamed register first, so
    /// an external copy pastes exactly like a kvim yank.
    fn publish_paste(
        &mut self,
        paste: PendingPaste,
        read: ClipboardRead,
        cx: &mut ClipboardCx<'_>,
    ) -> Step<ClipboardEffect> {
        let PendingPaste {
            command,
            count,
            register,
            target,
        } = paste;
        let buffer = target
            .as_ref()
            .map_or(cx.active, |target| target.origin.buffer);
        let notice = match read {
            ClipboardRead::Value(value) => {
                if cx.buffers.get(buffer).is_some() {
                    cx.registers.set_unnamed(register_value(value));
                    // The value came from the system clipboard, so it needs no
                    // write back.
                    self.revision = cx.registers.revision();
                }
                None
            }
            // A failed read falls back to the internal register, so a paste
            // always works.
            ClipboardRead::Fallback(notice) => notice,
        };
        let Some(target) = target else {
            return Step::done(Self::report(cx.out, notice));
        };
        Step {
            redraw: Redraw::Skipped,
            effects: Effects::one(ClipboardEffect::Paste {
                target,
                command,
                count,
                register,
                notice,
            }),
        }
    }

    /// Reports one clipboard notice on the message line.
    ///
    /// Every notice describes a clipboard that did not receive or return the
    /// value. The editor register still holds it, so the level stays a warning.
    pub(super) fn report(out: &mut Sinks, notice: Option<ClipboardNotice>) -> Redraw {
        let Some(notice) = notice else {
            return Redraw::Skipped;
        };
        out.message(notice.to_string(), MessageLevel::Warning);
        Redraw::Needed
    }

    /// Reports whether a waiting paste lands in this buffer.
    pub(super) fn paste_targets(&self, buffer: BufferId) -> bool {
        match &self.activity {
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
