//! The `impl Session` part of the clipboard unit: the host entry points, the
//! delegates that other files call, and the applier of its effects.

use std::num::NonZeroU32;

use kvim_clipboard::ClipboardFailure;
use kvim_editor::AutoIndent;
use kvim_input::Command;
use kvim_runtime::{ProcessOutput, ProcessRequest};
use kvim_workspace::BufferId;

use crate::language::Origin;
use crate::session::Session;
use crate::session::clipboard_ops::{
    ClipboardCx, ClipboardEffect, ClipboardState, ClipboardWork, PasteTarget,
};
use crate::session::effect::Step;
use crate::session::types::Redraw;

impl Session {
    /// Takes the clipboard command that the bounded process service must run.
    ///
    /// The event loop never runs a clipboard command itself, so the command
    /// leaves the session as a request and returns as one output. See
    /// `docs/responsiveness.md`.
    pub fn take_clipboard_request(&mut self) -> Option<ProcessRequest> {
        self.clipboard.take_request()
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
        let active = self.active();
        let step = self.clipboard.apply_result(
            output,
            &mut ClipboardCx {
                registers: &mut self.registers,
                buffers: &self.buffers,
                active,
                out: &mut self.out,
            },
        );
        let applied = self.apply_clipboard_step(step);
        // The held input after the paste must find a new register value
        // already queued for the system clipboard.
        self.reconcile_clipboard().or(applied)
    }

    /// Mirrors a new unnamed-register value into the system clipboard.
    pub(in crate::session) fn reconcile_clipboard(&mut self) -> Redraw {
        let active = self.active();
        let step = self.clipboard.reconcile(&mut ClipboardCx {
            registers: &mut self.registers,
            buffers: &self.buffers,
            active,
            out: &mut self.out,
        });
        self.apply_clipboard_step(step)
    }

    /// Starts one clipboard operation and resolves the one it displaces.
    pub(in crate::session) fn start_clipboard(&mut self, work: ClipboardWork) -> Redraw {
        let active = self.active();
        let step = self.clipboard.start(
            work,
            &mut ClipboardCx {
                registers: &mut self.registers,
                buffers: &self.buffers,
                active,
                out: &mut self.out,
            },
        );
        self.apply_clipboard_step(step)
    }

    /// Resolves the pending clipboard operation from internal state alone.
    #[cfg(test)]
    fn abandon_clipboard(&mut self) -> Redraw {
        let active = self.active();
        let step = self.clipboard.abandon(&mut ClipboardCx {
            registers: &mut self.registers,
            buffers: &self.buffers,
            active,
            out: &mut self.out,
        });
        self.apply_clipboard_step(step)
    }

    /// Records where the paste of the current key lands.
    pub(in crate::session) fn paste_target(&self) -> Option<PasteTarget> {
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
    pub(in crate::session) const fn names_another_register(register: Option<char>) -> bool {
        ClipboardState::names_another_register(register)
    }

    /// Reports whether a waiting paste lands in this buffer.
    pub(in crate::session) fn paste_targets(&self, buffer: BufferId) -> bool {
        self.clipboard.paste_targets(buffer)
    }

    /// Applies the effects of one step in order and returns the redraw of all.
    fn apply_clipboard_step(&mut self, step: Step<ClipboardEffect>) -> Redraw {
        let Step { redraw, effects } = step;
        effects.drain().fold(redraw, |redraw, effect| {
            redraw.or(self.apply_clipboard_effect(effect))
        })
    }

    /// Applies one clipboard effect at once.
    fn apply_clipboard_effect(&mut self, effect: ClipboardEffect) -> Redraw {
        match effect {
            ClipboardEffect::Paste {
                target,
                command,
                count,
                register,
                notice,
            } => {
                let applied = self.paste_at(target, command, count, register);
                applied.or(ClipboardState::report(&mut self.out, notice))
            }
            ClipboardEffect::Notice(notice) => ClipboardState::report(&mut self.out, notice),
        }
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
}

#[cfg(test)]
#[path = "clipboard_ops_tests.rs"]
mod tests;
