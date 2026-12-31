//! The event loop of [`Session`]: one terminal event, the clock, and the viewport reconciliation.

use super::*;

impl Session {
    /// Applies one normalized terminal event.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_terminal::{Key, KeyCode, PasteText, TerminalEvent};
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    ///
    /// let insert = TerminalEvent::Key(Key::plain(KeyCode::Char('i')));
    /// let _ = session.handle_event(insert, Duration::ZERO);
    /// let block =
    ///     TerminalEvent::Paste(PasteText::new("two words").expect("the block is bounded"));
    /// let _ = session.handle_event(block, Duration::ZERO);
    /// assert_eq!(session.buffer().to_string(), "two words\n");
    /// ```
    pub fn handle_event(&mut self, event: TerminalEvent, now: Duration) -> Redraw {
        self.begin_input(now);
        // `Ctrl-C` acts at once and never waits behind held input (D-023).
        let stops =
            matches!(&event, TerminalEvent::Key(key) if *key == Key::ctrl(KeyCode::Char('c')));
        if stops && let Some(redraw) = self.stop_waiting_work() {
            let settled = self.settle(now).or(redraw);
            self.note_redraw(settled);
            return settled;
        }
        // Input that acts on text or focus keeps its order behind a waiting
        // paste. A resize and a pointer motion change neither.
        let ordered = match &event {
            TerminalEvent::Resize { .. } | TerminalEvent::FocusGained => false,
            TerminalEvent::Key(_) if stops => false,
            TerminalEvent::Pointer(pointer) => pointer.action() != PointerAction::Motion,
            TerminalEvent::Key(_) | TerminalEvent::Paste(_) | TerminalEvent::Unsupported => true,
        };
        if event == TerminalEvent::FocusGained {
            // Neovim checks the loaded files when its terminal gets the focus
            // again. The check is the one that a workspace change starts.
            self.start_watch_reload();
            return Redraw::Skipped;
        }
        if ordered && self.holds_input() {
            return self.hold_input(HeldInput::Event(event));
        }
        if matches!(event, TerminalEvent::Key(_) | TerminalEvent::Paste(_)) {
            self.read_message();
        }
        let cancels_drag = match &event {
            TerminalEvent::Key(_)
            | TerminalEvent::Paste(_)
            | TerminalEvent::Resize { .. }
            | TerminalEvent::Unsupported => true,
            TerminalEvent::FocusGained => false,
            // A wheel scrolls the window and keeps the drag; the anchor is a
            // character position, so it survives the scroll.
            TerminalEvent::Pointer(_) => false,
        };
        if cancels_drag {
            self.pointer.cancel_drags();
        }
        let preserves_sidebar_click = matches!(
            &event,
            TerminalEvent::Pointer(pointer)
                if matches!(
                    pointer.action(),
                    PointerAction::Press(PointerButton::Left)
                        | PointerAction::Release(PointerButton::Left)
                        | PointerAction::Motion
                )
        );
        if !preserves_sidebar_click {
            self.pointer.set_sidebar_click(SidebarClickState::Idle);
        }
        let place = self.cursor_place();
        let follow_place = self.follow_place();
        let redraw = match event {
            TerminalEvent::Key(key) => self.handle_key(key, now),
            // One paste block is one input, so it becomes one edit transaction
            // and one undo unit. A float is decoration of one answer, so the
            // paste closes it exactly as a key does.
            TerminalEvent::Paste(text) => {
                if self.confirmation.is_open() {
                    Redraw::Skipped
                } else {
                    let closed = self.close_float();
                    self.insert_owned_text(text.as_str()).or(closed)
                }
            }
            TerminalEvent::Resize { columns, rows } => self.resize(Rect::new(0, 0, columns, rows)),
            TerminalEvent::Pointer(pointer) => {
                // kvim binds no pointer motion target, so a press, a drag, and
                // a wheel abort a waiting operator.
                if !matches!(
                    pointer.action(),
                    PointerAction::Motion | PointerAction::Release(_)
                ) {
                    self.resolver.abort_operator();
                }
                self.handle_pointer(pointer, self.out.clock)
            }
            // Input that no binding accepts resets every pending grammar phase,
            // so a rejected chord never runs the binding of its unmodified key.
            TerminalEvent::FocusGained => Redraw::Skipped,
            TerminalEvent::Unsupported => {
                if self.confirmation.is_open() {
                    Redraw::Skipped
                } else {
                    let resolution = self.resolver.unsupported();
                    self.apply_resolution(resolution)
                }
            }
        };
        let redraw = self.mark_seen_by_cursor(place).or(redraw);
        let redraw = self.pause_follow_by_input(follow_place).or(redraw);
        let settled = self.settle(now).or(redraw);
        self.note_redraw(settled);
        settled
    }

    /// Applies the state changes that the elapsed time alone causes.
    ///
    /// The which-key overlay and the notification overlay reach this path,
    /// because the pending sequence itself never expires.
    pub fn tick(&mut self, now: Duration) -> Redraw {
        self.begin_input(now);
        let settled = self.settle(now);
        self.note_redraw(settled);
        settled
    }

    /// Restores every derived value after one transition.
    ///
    /// The overlay rows and the viewports follow the state that the transition
    /// produced, so the next frame is consistent.
    pub(super) fn settle(&mut self, now: Duration) -> Redraw {
        // A resume, a return to Normal mode, or an answered question lets a
        // waiting move of the follow window happen.
        let followed = self.advance_follow();
        let target = self.pointer.scrolled.take();
        self.reconcile_viewports(match target {
            Some(PointerScrollTarget::Window(window)) => Some(window),
            _ => None,
        });
        if target != Some(PointerScrollTarget::Tree) {
            self.reconcile_tree();
        }
        if target != Some(PointerScrollTarget::Picker) {
            self.reconcile_picker();
        }
        if target != Some(PointerScrollTarget::Completion) {
            self.reconcile_completion();
        }
        let mirrored = self
            .reconcile_clipboard()
            .or(self.refresh_wait())
            .or(followed);
        let advanced = self
            .out
            .messages
            .notifications
            .advance(now, self.env.settings.notifications);
        let mirrored = mirrored.or(self.reconcile_recovery_question());
        let rows = self
            .out
            .messages
            .which_key
            .is_embedded()
            .then(|| self.resolver.which_key(now))
            .flatten();
        if !self.out.messages.which_key.show(rows) {
            return mirrored.or(advanced);
        }
        Redraw::Needed
    }

    /// Recomputes the layout for a new terminal size.
    pub(super) fn resize(&mut self, area: Rect) -> Redraw {
        if area == self.env.area {
            return Redraw::Skipped;
        }
        self.env.area = area;
        if let Some(picker) = &mut self.picker.open {
            picker.set_preview_rows(usize::from(area.height));
        }
        // No key answers a question before a frame of the new size shows it.
        self.confirmation.invalidate();
        self.windows
            .set_terminal(shell_areas(area, self.env.presentation).body);
        Redraw::Needed
    }

    /// Resizes every visible viewport to its text area and follows its cursor.
    ///
    /// The window tree sizes a viewport to the complete window rectangle,
    /// because it holds no buffer and no settings. The session knows the winbar
    /// row and the gutter width, so it publishes the real text area here. The
    /// scroll margin then applies to the cells that the reader actually sees.
    ///
    /// Every window reconciles against its own buffer and its own cursor, so a
    /// move in one window scrolls that window alone. See `docs/windows.md`.
    pub(super) fn reconcile_viewports(&mut self, scrolled: Option<WindowId>) {
        let display = self.env.settings.display;
        let regions: Vec<(WindowId, Rect)> = self
            .windows
            .layout()
            .regions()
            .iter()
            .filter(|region| region.kind == RegionKind::Surface)
            .map(|region| (region.id, region.area))
            .collect();
        for (id, area) in regions {
            if Some(id) == scrolled {
                continue;
            }
            let Some(buffer) = self.windows.buffer(id) else {
                continue;
            };
            let Some(file) = self.buffers.get(buffer) else {
                debug_assert!(false, "every window points at one loaded buffer");
                continue;
            };
            let text = file.text();
            let (area, _) = self.source_area(id, area);
            let geometry = text_surface_geometry(area, text, &display);
            let width = NonZeroU16::new(geometry.text_width()).unwrap_or(NonZeroU16::MIN);
            let height = NonZeroU16::new(geometry.content.height).unwrap_or(NonZeroU16::MIN);
            let Some(slot) = self.windows.state_mut(id) else {
                continue;
            };
            let resized = slot.resized(height, width);
            // A cursor line that is not resident keeps the view as it is. The
            // next reconciliation moves it, when the page arrived.
            *slot = resized.reconciled(text, &display).unwrap_or(resized);
        }
    }
}
