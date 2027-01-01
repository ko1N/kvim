//! A command that reaches text that is not resident, and its run on a worker.
//!
//! The event loop holds the lines that the windows show and one page on each
//! side. A command first runs on copies of the editing state and of the text
//! with those lines pinned. A command that reaches other text returns
//! `NotResident`. The copies are then dropped, the later input waits (D-017),
//! and the same command runs on a worker over text that reads every line. The
//! loop applies its result while the buffer still has the revision of the
//! request, so no command applies twice. `Ctrl-C` stops the wait (D-023). See
//! `docs/large-files.md`.
//!
//! [`EditRequest`] is the command as a value, so both runs make the same calls.
//! [`FarCommands`] owns the one run of the session.

use std::num::{NonZeroU8, NonZeroU32};

use tokio_util::sync::CancellationToken;

use kvim_core::{BufferRevision, EditTransaction, TextBuffer, TextRead, VisibleText};
use kvim_editor::{
    AutoIndent, CommandOutcome, EditContext, EditingState, PendingOperator, Registers, SearchQuery,
    WindowState,
};
use kvim_input::Command;
use kvim_settings::EditorSettings;
use kvim_ui::WindowId;
use kvim_workspace::BufferId;

use crate::session::large_file::{LargeAccess, ReadPages};

/// The number of runs that one far command gets on workers.
///
/// A result applies only to the state that its command started from. A state
/// that changed meanwhile runs the command once more from the present state.
///
/// Anchor: structure. One run can meet one change of the state. A second
/// change means that other work keeps changing the state, so the command is
/// dropped with a message, and the user gives it again.
pub(crate) const FAR_COMMAND_RUNS_MAX: u8 = 2;

/// One command of the editing state as a value.
///
/// The value holds each input of the command, so a run on the event loop and a
/// run on a worker give the same result for the same text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EditRequest {
    /// One command of Normal, Visual, or Insert mode.
    Command {
        command: Command,
        count: Option<NonZeroU32>,
        auto: AutoIndent,
        register: Option<char>,
    },
    /// One operator with the command that names its target.
    Operator {
        operator: PendingOperator,
        target: Command,
        count: Option<NonZeroU32>,
        register: Option<char>,
    },
    /// Literal text of Insert mode.
    InsertText(String),
    /// A line break of Insert mode.
    LineBreak(AutoIndent),
    /// The delete of the character before the cursor.
    DeleteBackward,
    /// The delete of the word before the cursor.
    DeleteWordBackward,
    /// The comment toggle with the line token of the language.
    ToggleComment(Option<&'static str>),
    /// The first move of an accepted search query.
    Search(SearchQuery),
}

/// What one run of an [`EditRequest`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EditRun {
    pub(crate) outcome: CommandOutcome,
    /// The transaction that the run applied to its text.
    pub(crate) transaction: Option<EditTransaction>,
}

impl EditRequest {
    /// Runs the command against one editing state, one text, and one view.
    ///
    /// The run is pure. With `NotResident` it can leave its arguments half
    /// changed, so the caller passes copies and drops them on that result.
    pub(crate) fn run(
        &self,
        editing: &mut EditingState,
        context: &mut EditContext<'_>,
        window: &mut WindowState,
    ) -> TextRead<EditRun> {
        let result = match self {
            Self::Command {
                command,
                count,
                auto,
                register,
            } => editing.apply_indented_with_register(
                context, window, *command, *count, *auto, *register,
            )?,
            Self::Operator {
                operator,
                target,
                count,
                register,
            } => editing.apply_operator(context, window, *operator, *target, *count, *register)?,
            Self::InsertText(text) => editing.insert_text(context, window, text)?,
            Self::LineBreak(auto) => editing.insert_line_break_indented(context, window, *auto)?,
            Self::DeleteBackward => editing.delete_backward(context, window)?,
            Self::DeleteWordBackward => editing.delete_word_backward(context, window)?,
            Self::ToggleComment(comment) => editing.toggle_comment(context, window, *comment)?,
            Self::Search(query) => {
                return Ok(EditRun {
                    outcome: editing.search(&context.read(), window, query)?,
                    transaction: None,
                });
            }
        };
        Ok(EditRun {
            outcome: result.outcome(),
            transaction: result.transaction().cloned(),
        })
    }

    /// Returns the name of the command, as the wait notice shows it.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Command { command, .. } => command.id(),
            Self::Operator { operator, .. } => operator.operator.motion_command().id(),
            Self::InsertText(_) => "insert",
            Self::LineBreak(_) => "line break",
            Self::DeleteBackward | Self::DeleteWordBackward => "delete",
            Self::ToggleComment(_) => "comment",
            Self::Search(_) => "search",
        }
    }
}

/// What a far command reads beside the text and the editing state.
#[derive(Clone, Debug)]
pub(crate) struct FarContext {
    pub(crate) settings: EditorSettings,
    /// The query of the last search, which `n` repeats.
    pub(crate) search: Option<SearchQuery>,
    pub(crate) language_indent_width: Option<NonZeroU8>,
    /// The file of a large buffer, and the lines of its other windows.
    pub(crate) large: Option<(LargeAccess, Vec<VisibleText>)>,
}

/// The state that one far command starts from.
///
/// The worker changes these copies. The session keeps equal copies, and it
/// applies the result only while its own state still equals them.
#[derive(Clone, Debug)]
pub(crate) struct FarState {
    pub(crate) text: TextBuffer,
    pub(crate) editing: EditingState,
    pub(crate) view: WindowState,
    pub(crate) registers: Registers,
}

/// One command that a worker runs over text that reads every line.
#[derive(Debug)]
pub(crate) struct FarCommandJob {
    identity: FarIdentity,
    request: EditRequest,
    context: FarContext,
    state: FarState,
}

/// The buffer, the window, and the revision that one far command belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FarIdentity {
    pub(crate) buffer: BufferId,
    pub(crate) window: WindowId,
    pub(crate) revision: BufferRevision,
    /// The number of the run. A stopped run never equals a later one.
    serial: u64,
}

/// The result of one far command.
#[derive(Debug)]
pub(crate) struct FarCommandResult {
    identity: FarIdentity,
    /// The state after the command, or `None` for a job that was cancelled
    /// before it started.
    done: Option<(FarState, EditRun)>,
    /// The pages of the view that the command left, for a large buffer.
    pages: Option<ReadPages>,
    /// Whether the command reached the end of a running load.
    load_end: bool,
}

impl FarCommandJob {
    /// Runs the command on a worker.
    ///
    /// The text holds no pin, so the run reads every line and cannot report
    /// text that is not resident. A rope reads from memory, so the run checks
    /// the cancel signal at its start alone. The gate of the driver drops the
    /// result of a run that `Ctrl-C` stopped.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> FarCommandResult {
        let Self {
            identity,
            request,
            context,
            mut state,
        } = self;
        let large = context.large.clone();
        if cancellation.is_cancelled() {
            return FarCommandResult {
                identity,
                done: None,
                pages: None,
                load_end: false,
            };
        }
        debug_assert!(
            large.is_some() || state.text.is_resident(0..state.text.line_count()),
            "the text of a worker holds no pin"
        );
        let FarState {
            text,
            editing,
            view,
            registers,
        } = &mut state;
        let mut command = |text: &mut TextBuffer| {
            let run = request.run(
                editing,
                &mut EditContext {
                    buffer: text,
                    settings: &context.settings,
                    search: context.search.as_ref(),
                    language_indent_width: context.language_indent_width,
                    registers,
                },
                view,
            );
            (run, text.reached_load_end(), near_text(view))
        };
        let ((run, load_end, _), pages) = match large {
            // A large buffer reads each page from its file. The pages of the
            // view behind the command come back with the result, so the loop
            // pins them before the view changes.
            Some((access, mut lines)) => access.on_worker(text, cancellation, command, |run, _| {
                lines.push(run.2.clone());
                lines
            }),
            None => (command(text), None),
        };
        FarCommandResult {
            identity,
            done: run.ok().map(|run| (state, run)),
            pages,
            load_end,
        }
    }
}

/// Returns the text that a view can show around its cursor.
///
/// The view moves to its cursor behind a command, so these lines and columns
/// hold each cell that it then shows.
pub(crate) fn near_text(view: &WindowState) -> VisibleText {
    let viewport = view.viewport();
    let rows = usize::from(viewport.height_rows().get());
    let cells = usize::from(viewport.width_cells().get());
    let (line, column) = (view.cursor().line().get(), view.cursor().column().get());
    VisibleText {
        lines: line.saturating_sub(rows)..line.saturating_add(rows).saturating_add(1),
        columns: column.saturating_sub(cells)..column.saturating_add(cells).saturating_add(1),
    }
}

/// The far command that the session waits for.
#[derive(Debug)]
struct FarWait {
    identity: FarIdentity,
    request: EditRequest,
    /// The state that the command started from.
    start: FarState,
    /// The number of this run of the command, from one.
    run: u8,
}

/// The one far command of the session.
///
/// Later input waits while a far command runs, so no second one starts.
#[derive(Debug, Default)]
pub(super) struct FarCommands {
    /// The job that the driver has not taken yet.
    queued: Option<FarCommandJob>,
    /// The command that runs or waits for its worker.
    waiting: Option<FarWait>,
    /// The number of commands that left the event loop.
    serial: u64,
}

/// A far result that the session can apply.
#[derive(Debug)]
pub(super) struct FarOutcome {
    pub(super) identity: FarIdentity,
    pub(super) request: EditRequest,
    /// The state that the command started from.
    pub(super) start: FarState,
    /// The number of the run that ended, from one.
    pub(super) run: u8,
    /// The state after the command and what the command did.
    pub(super) done: Option<(FarState, EditRun)>,
    /// The pages of the view behind the command, for a large buffer.
    pub(super) pages: Option<ReadPages>,
    /// Whether the command reached the end of a running load.
    pub(super) load_end: bool,
}

impl FarCommands {
    /// Reports whether a far command runs or waits for its worker.
    pub(super) const fn is_active(&self) -> bool {
        self.waiting.is_some()
    }

    /// Returns the name of the far command that runs, for the wait notice.
    pub(super) fn name(&self) -> Option<&'static str> {
        self.waiting.as_ref().map(|wait| wait.request.name())
    }

    /// Queues one command for a worker.
    ///
    /// `start` holds the state of the session, with a text that pins no line.
    pub(super) fn start(
        &mut self,
        buffer: BufferId,
        window: WindowId,
        request: EditRequest,
        context: FarContext,
        start: FarState,
        run: u8,
    ) {
        debug_assert!(
            self.waiting.is_none(),
            "later input waits while a far command runs"
        );
        self.serial += 1;
        let identity = FarIdentity {
            buffer,
            window,
            revision: start.text.edit_revision(),
            serial: self.serial,
        };
        self.queued = Some(FarCommandJob {
            identity,
            request: request.clone(),
            context,
            state: start.clone(),
        });
        self.waiting = Some(FarWait {
            identity,
            request,
            start,
            run,
        });
    }

    /// Takes the job that a worker runs.
    pub(super) fn take_job(&mut self) -> Option<FarCommandJob> {
        self.queued.take()
    }

    /// Ends the wait, as `Ctrl-C` and a failed worker do.
    ///
    /// Reports whether a command waited. Its result never applies after this.
    pub(super) fn stop(&mut self) -> bool {
        self.queued = None;
        self.waiting.take().is_some()
    }

    /// Takes the wait that one result answers.
    ///
    /// Returns `None` for the result of a run that was stopped.
    pub(super) fn finish(&mut self, result: FarCommandResult) -> Option<FarOutcome> {
        if self.waiting.as_ref()?.identity != result.identity {
            return None;
        }
        let wait = self.waiting.take()?;
        Some(FarOutcome {
            identity: wait.identity,
            request: wait.request,
            start: wait.start,
            run: wait.run,
            done: result.done,
            pages: result.pages,
            load_end: result.load_end,
        })
    }
}

#[cfg(test)]
#[path = "residency_tests.rs"]
mod tests;
