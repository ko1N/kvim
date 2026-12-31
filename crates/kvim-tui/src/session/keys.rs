//! Key resolution of [`Session`]: the resolver, its binding scope, and its context.

use super::*;

impl Session {
    /// Resolves one key and applies the command, the prompt edit, or the text.
    pub(super) fn handle_key(&mut self, key: Key, now: Duration) -> Redraw {
        if self.confirmation.is_open() {
            return self.drive_confirmation_key(dialog_key(key));
        }
        // A float is decoration of one answer. The float-scroll scope of the
        // shared registry names the steps of a float that hides rows, and
        // every other key closes it. See `docs/input-actions.md`.
        if let Some(step) = self
            .resolver
            .registry()
            .command(BindingScope::FloatScroll, &[key])
            .and_then(FloatStep::of_command)
            && self.language_wait.scroll_float(step)
        {
            return Redraw::Needed;
        }
        let closed = self.close_float();
        self.resolve_key(key, now).or(closed)
    }

    /// Resolves one key and applies what it names.
    pub(super) fn resolve_key(&mut self, key: Key, now: Duration) -> Redraw {
        // A pending which-key sequence owns `Backspace` and steps back one
        // level with it. Without a pending sequence the resolver consumes
        // nothing, so the insert-mode delete, the prompt delete, and the
        // sidebar parent step all keep the key.
        if key == Key::plain(KeyCode::Backspace) {
            match self.resolver.step_back() {
                // The step always changes the breadcrumb of the footer, and
                // `settle` compares the hint rows alone, so the repaint cannot
                // depend on the rows of the two levels differing.
                StepBack::Shortened | StepBack::Cleared => return Redraw::Needed,
                StepBack::NoPrefix => {}
            }
        }
        let resolution = self.resolver.resolve(key, now);
        self.apply_resolution(resolution)
    }

    /// Applies what one resolution names.
    pub(super) fn apply_resolution(&mut self, resolution: Resolution) -> Redraw {
        match resolution {
            Resolution::Command {
                command,
                count,
                register,
                operator,
            } => self.dispatch_command(command, count, register, operator),
            Resolution::Prompt(edit) => self.apply_prompt(edit),
            // A pending sequence and a cancelled sequence both change only the
            // which-key overlay, and `settle` publishes that change.
            Resolution::Pending | Resolution::Cancelled => Redraw::Skipped,
            // The Insert scope declares the editor as its text owner, so a
            // printable key becomes buffer text.
            Resolution::Text(value) => self.insert_typed(value),
            // No binding and no text owner took the key, so nothing changes.
            Resolution::NoMatch => Redraw::Skipped,
        }
    }

    /// Returns the scope that owns the keys while no prompt is open.
    pub(super) fn input_scope(&self) -> BindingScope {
        if self.picker.open.is_some() {
            BindingScope::Picker
        } else if self.sidebar_has_focus() {
            BindingScope::Sidebar
        } else {
            BindingScope::Mode(self.editing.mode())
        }
    }

    /// Moves input to the owner that holds the keys.
    ///
    /// Three owners can be open at the same time, and they own the keys in one
    /// order. An open confirmation owns them first because its dialog draws
    /// over the prompt and resolves input directly. One `Enter` therefore
    /// reaches the confirmation alone. An open prompt owns them next. The scope
    /// of the focus owns them last. Each owner therefore returns the keys to
    /// the next owner that is still open, so a question that opened over a
    /// prompt returns them to that prompt and not to the scope below it.
    ///
    /// The function derives the owner from the open state alone, so no caller
    /// records what to return to. Every entry point that opens or closes an
    /// owner calls it.
    pub(super) fn sync_context(&mut self) {
        let below = self.input_scope().context();
        let context = if self.confirmation.is_open() {
            below.open_confirmation()
        } else if let Some(prompt) = self.prompt.line.as_ref() {
            below.open_prompt(prompt.kind)
        } else {
            below
        };
        self.resolver.set_context(context);
    }
}
