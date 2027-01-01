//! The host-facing methods of [`Session`]: commands, literal input, accessors, status, and rendering.

use super::*;
use crate::render;

impl Session {
    /// Returns what this editor may reach of the system clipboard.
    #[inline]
    #[must_use]
    pub const fn clipboard_access(&self) -> ClipboardAccess {
        self.clipboard.access
    }

    /// Returns the identity that every published event of this editor carries.
    #[must_use]
    pub const fn instance(&self) -> EditorInstanceId {
        self.env.instance
    }

    /// Returns what the host granted this editor.
    #[must_use]
    pub const fn access(&self) -> EditorAccess {
        self.env.access
    }

    /// Returns the cursor shape that the current mode asks for.
    ///
    /// The host owns the terminal, so it decides whether to apply the request.
    #[must_use]
    pub const fn cursor_shape(&self) -> CursorShape {
        cursor_shape(self.editing.mode())
    }

    /// Returns the terminal rectangle that the session renders into.
    #[must_use]
    pub const fn area(&self) -> Rect {
        self.env.area
    }

    /// Accepts one new rectangle for this editor.
    ///
    /// The layout, the viewports, and the cursor all follow the accepted
    /// rectangle, so a host changes the geometry with this call and renders
    /// into the same rectangle afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`GeometryError::Empty`] for a rectangle without a cell. The
    /// editor keeps the rectangle that it accepted before.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let area = Rect::new(4, 2, 40, 12);
    /// session.set_area(area).expect("the rectangle holds cells");
    /// assert_eq!(session.area(), area);
    /// assert!(session.set_area(Rect::new(4, 2, 0, 12)).is_err());
    /// ```
    pub fn set_area(&mut self, area: Rect) -> Result<Redraw, GeometryError> {
        if area.width == 0 || area.height == 0 {
            return Err(GeometryError::Empty { area });
        }
        let redraw = self.resize(area);
        self.reconcile_viewports(None);
        self.reconcile_tree();
        self.reconcile_picker();
        let redraw = redraw.or(self.reconcile_recovery_question());
        self.note_redraw(redraw);
        Ok(redraw)
    }

    /// Renders one frame into the supplied cells.
    ///
    /// The editor writes only inside `area` and returns the cursor that the
    /// frame asks for. The host decides whether to apply that request.
    ///
    /// # Errors
    ///
    /// Returns [`GeometryError::Empty`] for a rectangle without a cell,
    /// [`GeometryError::OutsideBuffer`] for a rectangle that leaves the cell
    /// buffer, and [`GeometryError::Unreconciled`] for a rectangle that the
    /// editor did not accept through [`Session::set_area`]. Every error leaves
    /// every cell of the buffer unchanged.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::buffer::Buffer;
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let area = Rect::new(2, 1, 40, 12);
    /// let mut session = Session::new(area, EditorSettings::default(), root);
    /// let mut cells = Buffer::empty(Rect::new(0, 0, 60, 20));
    /// let cursor = session.draw(&mut cells, area).expect("the rectangle fits");
    /// assert!(cursor.position.is_some());
    ///
    /// // A rectangle that leaves the buffer changes no cell.
    /// let before = cells.clone();
    /// assert!(session.draw(&mut cells, Rect::new(40, 1, 40, 12)).is_err());
    /// assert_eq!(cells, before);
    /// ```
    pub fn draw(
        &self,
        buffer: &mut CellBuffer,
        area: Rect,
    ) -> Result<CursorRequest, GeometryError> {
        if area.width == 0 || area.height == 0 {
            return Err(GeometryError::Empty { area });
        }
        if area != self.env.area {
            return Err(GeometryError::Unreconciled {
                area,
                accepted: self.env.area,
            });
        }
        if !fits(area, buffer.area) {
            return Err(GeometryError::OutsideBuffer {
                area,
                buffer: buffer.area,
            });
        }
        // A window whose text is not resident ends the frame at that window.
        let position = render::draw(buffer, &self.visible()).ok().flatten();
        Ok(CursorRequest {
            position,
            shape: cursor_shape(self.editing.mode()),
        })
    }

    /// Applies one resolved command.
    ///
    /// The host owns the key resolver, so the editor receives the command and
    /// its count instead of a key. See `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorAccess, Refusal, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_access(EditorAccess::ViewOnly);
    /// let reduction = session.apply_command(Command::DeleteLine, None, None, Duration::ZERO);
    /// assert_eq!(reduction.refusal(), Some(Refusal::ViewOnly));
    /// ```
    #[must_use]
    pub fn apply_command(
        &mut self,
        command: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
        now: Duration,
    ) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Command {
                command,
                count,
                register,
            });
        }
        self.read_message();
        // The command reaches a waiting operator exactly as a key does.
        let resolution = self.resolver.apply(command, count, register);
        let redraw = self.apply_resolution(resolution);
        self.finish_input(redraw, now)
    }

    /// Applies one host-owned resolver decision through kvim's grammar.
    #[doc(hidden)]
    #[must_use]
    pub fn apply_semantic_dispatch(
        &mut self,
        dispatch: kvim_input::Dispatch<Command>,
        now: Duration,
    ) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Dispatch(dispatch));
        }
        self.read_message();
        let resolution = self.resolver.dispatch(dispatch);
        let redraw = self.apply_resolution(resolution);
        self.finish_input(redraw, now)
    }

    /// Inserts one run of literal text.
    ///
    /// The host owns the text fallback of its focused scope, so it hands the
    /// literal characters to the editor. An open question and an open prompt
    /// line take them first. Insert mode is the only buffer mode that takes
    /// them.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::Command;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// session.apply_command(Command::InsertBeforeCursor, None, None, Duration::ZERO);
    /// session.insert_literal("hi", Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "hi\n");
    /// ```
    #[must_use]
    pub fn insert_literal(&mut self, text: &str, now: Duration) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            // A held literal meets the bound of one paste block, so the queue
            // stays bounded in memory too.
            return match PasteText::new(text) {
                Ok(text) => self.hold_reduction(HeldInput::Literal(text)),
                Err(_) => self.finish_reduction(),
            };
        }
        self.read_message();
        let redraw = self.insert_owned_text(text);
        self.finish_input(redraw, now)
    }

    /// Applies one bounded paste as literal text.
    ///
    /// [`PasteText`] carries the bound, so no paste can exceed it. See
    /// `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_input::{Command, PasteText};
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// session.apply_command(Command::InsertBeforeCursor, None, None, Duration::ZERO);
    /// let block = PasteText::new("pasted").expect("the block is bounded");
    /// session.paste(&block, Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "pasted\n");
    /// ```
    #[must_use]
    pub fn paste(&mut self, text: &PasteText, now: Duration) -> Reduction {
        self.begin_input(now);
        if self.holds_input() {
            return self.hold_reduction(HeldInput::Paste(text.clone()));
        }
        self.read_message();
        let redraw = self.insert_owned_text(text.as_str());
        self.finish_input(redraw, now)
    }

    /// Returns the input context that this editor publishes.
    ///
    /// The host supplies this value to the shared resolver of its workspace,
    /// so the next resolution reads the current scope, the grammar phases, the
    /// text fallback, and the generation of this editor. See
    /// `docs/embedding.md`.
    #[must_use]
    pub fn input_context(&self) -> InputContextSnapshot<BindingScope> {
        self.resolver.snapshot()
    }

    /// Returns the focused context and optional resolver overlay scope.
    #[doc(hidden)]
    #[must_use]
    pub fn binding_context(&self) -> (InputContextSnapshot<BindingScope>, Option<BindingScope>) {
        let context = self.resolver.dispatch_context();
        (context.focus, context.overlay)
    }

    /// Cancels every pending semantic phase of this editor.
    ///
    /// A workspace composer proposes this effect before it moves focus or
    /// overlay ownership. The call closes an open question and an open prompt
    /// line, and it clears the count, the operator, the register, and the text
    /// object. The host then reads [`Session::input_context`] and resumes the
    /// proposed transition.
    #[must_use]
    pub fn cancel_pending(&mut self, now: Duration) -> Reduction {
        self.begin_input(now);
        let mut redraw = Redraw::Skipped;
        // The question owns the keys above the prompt, so it closes first and
        // the prompt below it closes next.
        match self.confirmation.question() {
            // A cancel is not the answer no, which lets a closing save close
            // its window. It drops the question and keeps the file.
            Some(OpenQuestion::Confirm(_)) if self.asks_about_result() => {
                self.confirmation.close();
                self.sync_context();
                redraw = self.start_waiting().or(Redraw::Needed);
            }
            Some(OpenQuestion::Confirm(_)) => {
                redraw = self.answer_confirmation(YesNo::No).or(redraw);
            }
            // The record stays undecided, so no decision is lost.
            Some(OpenQuestion::Recovery(_)) => {
                let later = QuestionInput::Answered(RecoveryDecision::Defer);
                redraw = self.answer_recovery(later).or(redraw);
            }
            None => {}
        }
        if self.prompt.line.is_some() {
            redraw = self.apply_prompt(PromptEdit::Cancel).or(redraw);
        }
        let _ = self.resolver.cancel();
        self.finish_input(redraw, now)
    }

    /// Returns whether an open of this session takes a recovery record name.
    /// A view-only session takes no lock and writes nothing.
    pub(super) const fn recovery_lookup(&self) -> RecoveryLookup {
        match self.env.access {
            EditorAccess::ReadWrite => RecoveryLookup::Claim,
            EditorAccess::ViewOnly => RecoveryLookup::Skip,
        }
    }

    /// Returns the text of the active buffer.
    #[must_use]
    pub fn buffer(&self) -> &TextBuffer {
        self.active_buffer().text()
    }

    /// Returns the active buffer.
    #[must_use]
    pub fn active_buffer(&self) -> &FileBuffer {
        self.buffers
            .get(self.active())
            .expect("the session always keeps the active buffer loaded")
    }

    /// Returns the loaded buffers.
    #[must_use]
    pub const fn buffers(&self) -> &Buffers {
        &self.buffers
    }

    /// Reports whether any loaded buffer has unsaved changes.
    #[doc(hidden)]
    #[must_use]
    pub fn has_modified_buffer(&self) -> bool {
        self.buffers.has_modified_buffer()
    }

    /// Returns the identity of the active buffer.
    #[must_use]
    pub fn active(&self) -> BufferId {
        self.windows
            .buffer(self.windows.focused_window())
            .unwrap_or(self.follow.followed)
    }

    /// Returns semantic editor facts without formatting or I/O.
    #[doc(hidden)]
    #[must_use]
    pub fn status(&self) -> EditorStatus<'_> {
        editor_status(EditorStatusContext {
            active: self.active(),
            buffers: &self.buffers,
            windows: &self.windows,
            mode: self.editing.mode(),
            settings: &self.env.settings,
            languages: self.analysis.languages,
            language: &self.language,
            older_findings: self.language_wait.older_findings(),
            instance: self.env.instance,
            access: self.env.access,
        })
    }

    /// Returns the active editor mode.
    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.editing.mode()
    }

    /// Returns the window tree and its layout.
    #[must_use]
    pub const fn windows(&self) -> &Windows {
        &self.windows
    }

    /// Reports whether the editor keeps reading terminal events.
    #[must_use]
    pub const fn run_state(&self) -> RunState {
        self.run
    }

    /// Returns the elapsed time of the next state change that no event causes.
    ///
    /// Two changes reach this path. The which-key overlay appears after its
    /// delay, and a pending sequence holds no deadline and waits for the next
    /// key. The notification overlay advances its spinner and removes a
    /// finished item after its lifetime. The event loop therefore waits for a
    /// terminal event or for the earlier of these two times, never for a frame
    /// interval. See `docs/responsiveness.md`.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        let overlay = self
            .out
            .messages
            .which_key
            .is_embedded()
            .then(|| self.resolver.overlay_deadline())
            .flatten()
            .filter(|_| !self.out.messages.which_key.is_showing());
        let notifications = self
            .out
            .messages
            .notifications
            .next_deadline(self.env.settings.notifications);
        [
            overlay,
            notifications,
            self.language_wait.deadline(),
            self.language_wait.older_deadline(),
            self.late_analysis_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Records the elapsed time that the event loop reported.
    ///
    /// The loop calls this before it applies a background result, because such
    /// a result carries no time of its own and may report a message that the
    /// notification overlay must expire later. See `docs/responsiveness.md`.
    pub fn advance_clock(&mut self, now: Duration) {
        self.out.clock = self.out.clock.max(now);
    }

    #[cfg(test)]
    pub(crate) const fn clock(&self) -> Duration {
        self.out.clock
    }

    /// Renders one frame of the visible state.
    ///
    /// The call changes no state, so a caller may render the same session
    /// twice and receive the same frame.
    pub fn render(&self, frame: &mut Frame<'_>) {
        render::frame(frame, &self.visible());
    }

    /// Returns the borrowed state that one frame reads.
    pub(crate) fn visible(&self) -> Visible<'_> {
        Visible {
            instance: self.env.instance,
            access: self.env.access,
            area: self.env.area,
            presentation: self.env.presentation,
            theme: self.env.theme,
            settings: &self.env.settings,
            windows: &self.windows,
            tree: &self.sidebar.tree,
            picker: self.picker.open.as_ref(),
            buffers: &self.buffers,
            active: self.active(),
            analysis: &self.analysis.buffers,
            languages: self.analysis.languages,
            language: &self.language,
            older_findings: self.language_wait.older_findings(),
            source_presentation: self.source.presentation.as_ref(),
            commit_marks: &self.commit,
            incoming: &self.incoming,
            follow: self.follow_label(),
            large: &self.large,
            editing: &self.editing,
            search: self.search.active.as_ref(),
            prompt: self.prompt.line.as_ref(),
            confirmation: self.confirmation.question(),
            message: self.out.messages.message.as_ref(),
            float: self.language_wait.float(),
            which_key: self.out.messages.which_key.rows().map(|rows| WhichKeyView {
                rows,
                pending: self.resolver.pending_keys(),
            }),
            notifications: &self.out.messages.notifications,
        }
    }
}
