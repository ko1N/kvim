//! The `impl Session` part of the far commands: the run of one command on
//! pinned copies, the job for a worker, and the apply of its result.

use std::mem;
use std::ops::Range;

use kvim_core::{TextBuffer, VisibleText};
use kvim_editor::{CommandOutcome, EditContext, EditingState, Registers};
use kvim_workspace::BufferId;

use crate::session::Session;
use crate::session::editing::NO_COMMENT_TOKEN_NOTE;
use crate::session::large_file::LARGE_READ_ONLY_NOTE;
use crate::session::messages::MessageLevel;
use crate::session::residency::{
    EditRequest, FAR_COMMAND_RUNS_MAX, FarCommandJob, FarCommandResult, FarContext, FarOutcome,
    FarState,
};
use crate::session::search::ActiveSearch;
use crate::session::types::Redraw;
use crate::session::waiting::StoppedWork;

/// The message of a far command that `Ctrl-C` stopped.
pub(crate) const FAR_COMMAND_STOPPED_NOTE: &str = "the command was stopped";

/// The message of a command over a text that no register holds.
pub(crate) const REGISTER_SKIPPED_NOTE: &str =
    "the text is larger than a register holds; the register is unchanged";

/// The message of a far command that met a changed state on each of its runs.
pub(crate) const FAR_COMMAND_DROPPED_NOTE: &str =
    "the text changed while the command ran; the command and the keys after it were dropped";

impl Session {
    /// Runs one command of the user and reports its outcome.
    ///
    /// A command that left for a worker reports nothing now. Its result runs
    /// the same report later.
    pub(in crate::session) fn run_request(&mut self, request: EditRequest) -> Redraw {
        self.run_request_again(request, 1)
    }

    /// Runs one command as its run number `run` and reports its outcome.
    pub(super) fn run_request_again(&mut self, request: EditRequest, run: u8) -> Redraw {
        match self.edit_request(request.clone(), run) {
            Some(outcome) => self.after_request(&request, outcome),
            None => Redraw::Skipped,
        }
    }

    /// Runs one command against the buffer and the view of the focused window.
    ///
    /// Returns `None` for a command that reached text that is not resident. A
    /// worker then runs it, and later input waits for the result (D-017).
    fn edit_request(&mut self, request: EditRequest, attempt: u8) -> Option<CommandOutcome> {
        let window = self.windows.focused_window();
        let buffer = self.active();
        let Some(view) = self.windows.state(window) else {
            debug_assert!(false, "the focused window is always a leaf of the tree");
            return Some(CommandOutcome::Unhandled);
        };
        let pins = self.visible_text(buffer);
        let language_indent_width = self.language_indent_width(buffer);
        let search = self.search.active.as_ref().map(|search| &search.query);
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the session always keeps the active buffer loaded");
            return Some(CommandOutcome::Unhandled);
        };
        // The tree move reads the text as it was before the change. The
        // snapshot shares the rope, so it costs no text memory.
        let before = file.text().snapshot();
        file.text_mut()
            .pin_lines(pins.iter().map(|visible| visible.lines.clone()));
        let text = file.text_mut();
        if !text.is_large() && text.is_resident(0..text.line_count()) {
            // The windows show the complete text, so no read can fail and the
            // command needs no copy.
            text.pin_all();
            let mut editing = mem::take(&mut self.editing);
            let mut view = view;
            let run = request.run(
                &mut editing,
                &mut EditContext {
                    buffer: text,
                    settings: &self.env.settings,
                    search,
                    language_indent_width,
                    registers: &mut self.registers,
                },
                &mut view,
            );
            self.editing = editing;
            let Ok(run) = run else {
                debug_assert!(false, "a text without pins reads every line");
                return Some(CommandOutcome::Unhandled);
            };
            return Some(self.finish_edit(buffer, Some(window), &before, view, &run));
        }
        // The copy keeps the pins, and the text of the buffer drops them.
        let mut copy = FarState {
            text: text.clone(),
            editing: self.editing.clone(),
            view,
            registers: self.registers.clone(),
        };
        text.pin_all();
        let run = request.run(
            &mut copy.editing,
            &mut EditContext {
                buffer: &mut copy.text,
                settings: &self.env.settings,
                search,
                language_indent_width,
                registers: &mut copy.registers,
            },
            &mut copy.view,
        );
        match run {
            // A buffer whose load ended early keeps its text as it is.
            Ok(_)
                if copy.text.revision() != before.revision() && self.large.is_read_only(buffer) =>
            {
                self.set_message(LARGE_READ_ONLY_NOTE, MessageLevel::Warning);
                Some(CommandOutcome::Applied)
            }
            Ok(run) => {
                self.adopt(buffer, copy.text, copy.editing, copy.registers);
                Some(self.finish_edit(buffer, Some(window), &before, copy.view, &run))
            }
            // The command reached the end of a running load. It waits for the
            // load and runs again when the buffer grew.
            Err(_) if copy.text.reached_load_end() => {
                self.wait_for_load(buffer, window, request, attempt);
                None
            }
            Err(_) => {
                // The copies are half changed, so they go. The worker starts
                // from the state of the session.
                let start = FarState {
                    text: text.clone(),
                    editing: self.editing.clone(),
                    view,
                    registers: self.registers.clone(),
                };
                let context = FarContext {
                    settings: self.env.settings,
                    search: search.cloned(),
                    language_indent_width,
                    large: self.large.access(buffer).map(|access| (access, pins)),
                };
                self.far
                    .start(buffer, window, request, context, start, attempt);
                None
            }
        }
    }

    /// Makes the result of one run the state of the session.
    fn adopt(
        &mut self,
        buffer: BufferId,
        mut text: TextBuffer,
        editing: EditingState,
        registers: Registers,
    ) {
        text.pin_all();
        if let Some(file) = self.buffers.get_mut(buffer) {
            *file.text_mut() = text;
        }
        self.editing = editing;
        self.registers = registers;
    }

    /// Returns the lines of one buffer that its windows show.
    ///
    /// `TextBuffer::pin_lines` adds one page on each side of each range.
    pub(in crate::session) fn visible_lines(&self, buffer: BufferId) -> Vec<Range<usize>> {
        self.windows
            .window_ids()
            .into_iter()
            .filter(|window| self.windows.buffer(*window) == Some(buffer))
            .filter_map(|window| self.windows.state(window))
            .map(|view| {
                let viewport = view.viewport();
                let first = viewport.first_line().min(view.cursor().line().get());
                let end = viewport
                    .first_line()
                    .saturating_add(usize::from(viewport.height_rows().get()))
                    .max(view.cursor().line().get() + 1);
                first..end
            })
            .collect()
    }

    /// Returns the lines of one buffer that its windows show, with the source
    /// columns that each window shows of them.
    ///
    /// The columns hold the cursor too, so a command on the cursor line
    /// reads resident text (`docs/large-files.md`).
    pub(in crate::session) fn visible_text(&self, buffer: BufferId) -> Vec<VisibleText> {
        self.windows
            .window_ids()
            .into_iter()
            .filter(|window| self.windows.buffer(*window) == Some(buffer))
            .filter_map(|window| self.windows.state(window))
            .map(|view| {
                let viewport = view.viewport();
                let first = viewport.first_line().min(view.cursor().line().get());
                let end = viewport
                    .first_line()
                    .saturating_add(usize::from(viewport.height_rows().get()))
                    .max(view.cursor().line().get() + 1);
                let left = viewport.left_column().min(view.cursor().column().get());
                let right = viewport
                    .left_column()
                    .saturating_add(usize::from(viewport.width_cells().get()))
                    .max(view.cursor().column().get() + 1);
                VisibleText {
                    lines: first..end,
                    columns: left..right,
                }
            })
            .collect()
    }

    /// Reports the outcome of one command of the user.
    ///
    /// A command that ran on the event loop and one that a worker ran both end
    /// here, so both show the same report.
    fn after_request(&mut self, request: &EditRequest, outcome: CommandOutcome) -> Redraw {
        let redraw = self.report_request(request, outcome);
        // A text above the register limit changes as the command says, and it
        // fills no register (`docs/large-files.md`).
        if self.registers.take_skipped() {
            self.set_message(REGISTER_SKIPPED_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        redraw
    }

    fn report_request(&mut self, request: &EditRequest, outcome: CommandOutcome) -> Redraw {
        self.sync_context();
        match request {
            EditRequest::ToggleComment(_) if outcome == CommandOutcome::Unhandled => {
                self.set_message(NO_COMMENT_TOKEN_NOTE, MessageLevel::Warning);
                Redraw::Needed
            }
            EditRequest::Search(query) => {
                self.search.active = Some(ActiveSearch {
                    query: query.clone(),
                });
                if outcome == CommandOutcome::SearchMissed {
                    self.set_message("no match", MessageLevel::Warning);
                }
                Redraw::Needed
            }
            _ => self.report(outcome),
        }
    }

    /// Takes the far command that a worker runs.
    pub(crate) fn take_far_command_job(&mut self) -> Option<FarCommandJob> {
        self.far.take_job()
    }

    /// Applies the result of one far command.
    ///
    /// The result applies only while the session still holds the state that
    /// the command started from. A state that changed meanwhile, for example
    /// by an outside change of the file, runs the command again from the
    /// present state. So no command applies twice, and none is lost.
    pub(crate) fn apply_far_command_result(&mut self, result: FarCommandResult) -> Redraw {
        let Some(FarOutcome {
            identity,
            request,
            start,
            run: ended,
            done,
            pages,
            load_end,
        }) = self.far.finish(result)
        else {
            return Redraw::Skipped;
        };
        let (buffer, window) = (identity.buffer, identity.window);
        if self.active() != buffer || self.windows.focused_window() != window {
            self.drop_held_input();
            self.set_message(FAR_COMMAND_DROPPED_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        if done.is_none() && load_end {
            // The load can have gone on while the worker ran.
            self.wait_for_load(buffer, window, request, ended);
            return self.resume_load_wait(buffer);
        }
        let unchanged = self
            .buffers
            .get(buffer)
            .is_some_and(|file| file.text().edit_revision() == identity.revision)
            && self.windows.state(window) == Some(start.view)
            && self.editing == start.editing
            && self.registers == start.registers;
        let Some((done, run)) = done.filter(|_| unchanged) else {
            if ended >= FAR_COMMAND_RUNS_MAX {
                self.drop_held_input();
                self.set_message(FAR_COMMAND_DROPPED_NOTE, MessageLevel::Warning);
                return Redraw::Needed;
            }
            return self.run_request_again(request, ended + 1);
        };
        let Some(before) = self.buffers.get(buffer).map(|file| file.text().snapshot()) else {
            debug_assert!(false, "the check above found the buffer");
            return Redraw::Skipped;
        };
        let mut done = done;
        if self.large.is_read_only(buffer) && done.text.edit_revision() != identity.revision {
            self.set_message(LARGE_READ_ONLY_NOTE, MessageLevel::Warning);
            return Redraw::Needed;
        }
        // The index grew while the worker ran, and the result keeps that part.
        if let (Some(result), Some(live)) = (done.text.paged_text_mut(), before.paged_text()) {
            result.adopt_load(live);
        }
        if let Some(pages) = pages {
            self.large.pin_pages(buffer, pages);
        }
        self.adopt(buffer, done.text, done.editing, done.registers);
        let outcome = self.finish_edit(buffer, Some(window), &before, done.view, &run);
        self.reconcile_viewports(None);
        self.after_request(&request, outcome).or(Redraw::Needed)
    }

    /// Ends a far command whose worker gave no result.
    pub(crate) fn abandon_far_command(&mut self) -> Redraw {
        if !self.far.stop() {
            return Redraw::Skipped;
        }
        self.drop_held_input();
        self.set_message(FAR_COMMAND_STOPPED_NOTE, MessageLevel::Warning);
        Redraw::Needed
    }

    /// Stops the far command that runs, as `Ctrl-C` does (D-023).
    ///
    /// Reports whether one ran. The input that waited behind it is dropped.
    pub(in crate::session) fn stop_far_command(&mut self) -> bool {
        if self.large.stop_wait() {
            self.drop_held_input();
            self.set_message(FAR_COMMAND_STOPPED_NOTE, MessageLevel::Info);
            return true;
        }
        if !self.far.stop() {
            return false;
        }
        self.stopped_work.push(StoppedWork::FarCommand);
        self.drop_held_input();
        self.set_message(FAR_COMMAND_STOPPED_NOTE, MessageLevel::Info);
        true
    }

    /// Reports whether a far command runs.
    pub(in crate::session) const fn far_command_runs(&self) -> bool {
        self.far.is_active() || self.large.waits_for_load()
    }

    /// Returns the wait notice of the far command that runs.
    pub(in crate::session) fn far_command_notice(&self) -> Option<String> {
        if let Some((name, percent)) = self.large.waiting_command() {
            let loaded = percent.map_or_else(String::new, |percent| format!(" ({percent} %)"));
            return Some(format!(
                "{name} waits for the load of the file{loaded}; Ctrl-C stops it"
            ));
        }
        self.far
            .name()
            .map(|name| format!("running {name} over text that is not loaded; Ctrl-C stops it"))
    }
}

#[cfg(test)]
#[path = "residency_tests.rs"]
mod tests;
