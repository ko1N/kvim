//! The terminal event loop of the standalone editor.
//! Adapted from ReviewGraph (MIT), src/tui.rs.
//!
//! This module is the imperative shell of the standalone editor. It alone owns
//! raw mode, the alternate screen, terminal input and output, process signals,
//! panic restoration, cursor application, redraw scheduling, and shutdown
//! order. `WorktreeEditor` owns visible editor state and bounded background
//! execution, but it owns no terminal and no process event loop.
//!
//! The loop forwards normalized input to one `WorktreeEditor`, routes opaque
//! completions back to that editor, and draws only after a visible change. It
//! performs no filesystem, process, Git, language-server, formatter, or syntax
//! work. See `docs/responsiveness.md` and `docs/embedding.md`.

use std::env;
use std::ffi::OsString;
use std::io::{self, Write as _, stderr, stdout};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use thiserror::Error;
use tokio::time::sleep;

use kvim_embed::{
    ServicePolicy, WAIT_NOTICE_DELAY, WorktreeBindingMode, WorktreeCapabilities,
    WorktreeCursorShape, WorktreeEditor, WorktreeEvent, WorktreeFileReach, WorktreeInput,
    WorktreePresentation, WorktreeRunState, WorktreeUnconfirmedWrite, WorktreeUpdate,
};
use kvim_input::{BindingScope, Mode};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::EditorSettings;
use kvim_terminal::{
    CrosstermControl, CursorShape, EventSource, JobControlSource, JobSignal, Key, KeyCode,
    TerminalControl, TerminalError, TerminalEvent, TerminalSession, TerminationSignal,
    TerminationSource, request_stop, stop_can_end, stop_process,
};

/// The message of an exit that still writes after [`WAIT_NOTICE_DELAY`].
///
/// The terminal is restored then, so `Ctrl-C` reaches the editor as a signal.
const EXIT_WAIT_NOTE: &str = "kvim: finishing writes; Ctrl-C quits without waiting";

/// A failure that ends the editor.
#[derive(Debug, Error)]
pub enum EditorError {
    /// A terminal setup or restore step failed.
    #[error(transparent)]
    Terminal(TerminalError),
    /// Writing one frame to the terminal failed.
    #[error("the terminal draw failed")]
    Draw(#[source] io::Error),
    /// The terminal event stream failed with an error that a repeated read
    /// cannot cure.
    #[error("the terminal event stream failed")]
    EventStream(#[source] TerminalError),
    /// The editor facade could not open.
    #[error("the worktree editor could not open")]
    Open(#[source] kvim_embed::WorktreeOpenError),
}

/// Whether every requested save and tree change of one run is confirmed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Writes {
    /// No requested write was given up.
    Confirmed,
    /// The report names at least one write without its confirmed result.
    Unconfirmed,
}

/// Whether the editor panics on purpose after its first frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PanicProbe {
    /// Run normally.
    #[default]
    Disabled,
    /// Panic after the first frame.
    AfterFirstFrame,
}

enum Step {
    Handled(WorktreeUpdate),
    Input(TerminalEvent, Duration),
    Completed(kvim_embed::WorktreeCompletion),
    /// A job-control signal of the process.
    Job(JobSignal),
    /// The panic hook restored the terminal under the running editor.
    Damaged,
    Stop,
    Failed(TerminalError),
}

pub(super) fn standalone_binary_preset() -> (WorktreeBindingMode, WorktreePresentation) {
    (
        WorktreeBindingMode::FacadeResolved,
        WorktreePresentation::standalone(),
    )
}

/// Runs the editor until it closes its last window.
///
/// The terminal is restored before the editor waits for its last writes. A
/// write that does not end then never holds the terminal, and `Ctrl-C` of the
/// restored terminal ends the wait (D-023, D-024). A termination signal and a
/// closed terminal take the same path: kvim waits for the recovery records and
/// the running write, and a further `SIGINT` or `SIGTERM` ends the wait. The
/// result says whether a requested save was given up.
pub async fn run(
    settings: EditorSettings,
    root: WorktreeRoot,
    path: Option<WorktreeRelativePath>,
    probe: PanicProbe,
) -> Result<Writes, EditorError> {
    let mut terminal =
        TerminalSession::enter(CrosstermControl::new()).map_err(EditorError::Terminal)?;
    // One source serves the complete run, so no signal is lost while the
    // terminal is restored.
    let mut terminations = TerminationSource::from_process();
    let outcome = drive(
        &mut terminal,
        &mut terminations,
        settings,
        root,
        path,
        probe,
    )
    .await;
    // A closed terminal refuses the restore, and the writes still finish.
    let restored = terminal.restore().map_err(EditorError::Terminal);
    let (editor, outcome) = match outcome {
        Ok(end) => (Some(end.editor), end.outcome),
        Err(error) => (None, Err(error)),
    };
    let saves = match editor {
        Some(editor) => close(editor, &mut terminations).await,
        None => Writes::Confirmed,
    };
    restored?;
    outcome.map(|()| saves)
}

/// The editor that left its event loop, and how the loop ended.
struct DriveEnd {
    editor: WorktreeEditor,
    outcome: Result<(), EditorError>,
}

impl DriveEnd {
    /// The end of a loop that lost its terminal. The writes still finish.
    fn failed(editor: WorktreeEditor, error: TerminalError) -> Self {
        Self {
            editor,
            outcome: Err(EditorError::Terminal(error)),
        }
    }
}

/// Reports whether `event` is the key that suspends the editor in `scope`.
///
/// `Ctrl-Z` suspends Neovim in Normal and Visual mode (D-007). The file tree
/// reads its keys as Normal mode does. In Insert mode, in a prompt, and in a
/// picker the key belongs to the text.
pub(super) fn asks_for_stop(event: &TerminalEvent, scope: BindingScope) -> bool {
    let suspends = match scope {
        BindingScope::Mode(mode) => mode != Mode::Insert,
        BindingScope::Sidebar => true,
        _ => false,
    };
    suspends && *event == TerminalEvent::Key(Key::ctrl(KeyCode::Char('z')))
}

/// Prepares a complete frame after another owner wrote to the screen.
///
/// The shell owns the screen while the process is stopped, and the panic hook
/// leaves the alternate screen. The frame of the terminal no longer matches
/// its record then, and the size can differ.
fn restored_screen(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    editor: &mut WorktreeEditor,
    start: Instant,
) -> Result<WorktreeUpdate, TerminalError> {
    terminal.clear().map_err(TerminalError::Control)?;
    let size = terminal.size().map_err(TerminalError::Control)?;
    let resize = WorktreeInput::Resize {
        columns: size.width,
        rows: size.height,
    };
    let _ = editor
        .input(resize, start.elapsed())
        .expect("the standalone editor owns its physical resolver");
    Ok(WorktreeUpdate::Redraw)
}

const fn terminal_shape(shape: WorktreeCursorShape) -> CursorShape {
    match shape {
        WorktreeCursorShape::Bar => CursorShape::Bar,
        WorktreeCursorShape::Block => CursorShape::Block,
    }
}

async fn drive<C: TerminalControl>(
    session: &mut TerminalSession<C>,
    terminations: &mut TerminationSource,
    settings: EditorSettings,
    root: WorktreeRoot,
    path: Option<WorktreeRelativePath>,
    probe: PanicProbe,
) -> Result<DriveEnd, EditorError> {
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout())).map_err(EditorError::Draw)?;
    let size = terminal.size().map_err(EditorError::Draw)?;
    let area = Rect::new(0, 0, size.width, size.height);
    let root_path = root.as_path().to_path_buf();
    let capabilities = WorktreeCapabilities {
        git: ServicePolicy::BuiltIn,
        watcher: ServicePolicy::BestEffortBuiltIn,
        language: ServicePolicy::BestEffortBuiltIn,
        clipboard: ServicePolicy::BuiltIn,
    };
    let (binding_mode, presentation) = standalone_binary_preset();
    let mut builder = WorktreeEditor::builder(&root_path, area)
        .settings(settings)
        .capabilities(capabilities)
        .binding_mode(binding_mode)
        .presentation(presentation)
        // The user of this binary names files, and no host owns a border.
        .file_reach(WorktreeFileReach::AnyPath)
        // A typed path reads its variables through this binary alone.
        .variables(|name| env::var_os(name));
    // This binary is the only reader of these two variables. Every library
    // receives the directories as values.
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let state = state_directory(env::var_os("XDG_STATE_HOME"), home.as_deref());
    if let Some(directory) = state.directory {
        builder = builder.state_directory(directory);
    }
    if let Some(home) = home {
        builder = builder.home_directory(home);
    }
    let mut editor = builder.open().map_err(EditorError::Open)?;
    if let Some(warning) = state.warning {
        editor.record_warning(warning);
    }
    if let Some(path) = path {
        let _ = editor.open_initial_file(path);
    }

    let mut events = EventSource::from_terminal();
    let mut jobs = JobControlSource::from_process();
    let damage = session.damage();
    let start = Instant::now();
    let _ = dispatch(&mut editor);
    let mut shape = draw(&mut terminal, session, &editor)?;
    assert!(
        probe == PanicProbe::Disabled,
        "the panic probe of the environment asks for this panic"
    );

    let mut caught_up = None;
    while editor.run_state() == WorktreeRunState::Running {
        let now = start.elapsed();
        let step = match editor.next_deadline() {
            Some(deadline) if deadline > now => tokio::select! {
                event = events.next_event() => apply_event(event, start.elapsed()),
                completed = editor.ready() => Step::Completed(completed),
                _ = terminations.recv() => Step::Stop,
                signal = jobs.recv() => Step::Job(signal),
                () = damage.recv() => Step::Damaged,
                () = sleep(deadline - now) => Step::Handled(editor.tick(start.elapsed())),
            },
            Some(deadline) if caught_up != Some(deadline) => {
                caught_up = Some(deadline);
                Step::Handled(editor.tick(now))
            }
            Some(_) | None => tokio::select! {
                event = events.next_event() => apply_event(event, start.elapsed()),
                completed = editor.ready() => Step::Completed(completed),
                _ = terminations.recv() => Step::Stop,
                signal = jobs.recv() => Step::Job(signal),
                () = damage.recv() => Step::Damaged,
            },
        };
        let step = match step {
            Step::Input(event, now) if asks_for_stop(&event, editor.input_context().scope) => {
                // The signal goes to the process group, as the terminal sends
                // it outside raw mode. This loop reads it as `Step::Job`. A
                // request that fails stops nothing.
                if stop_can_end() {
                    let _ = request_stop();
                }
                // The key ends a pending count, as each command does.
                Step::Handled(
                    editor
                        .input(WorktreeInput::Unsupported, now)
                        .expect("the standalone editor owns its physical resolver"),
                )
            }
            Step::Job(signal) => {
                let outcome = match signal {
                    JobSignal::Stop if stop_can_end() => session.stop_with(stop_process),
                    // Nothing could continue the process, so it keeps running.
                    JobSignal::Stop => continue,
                    // The shell owned the screen while the process was stopped.
                    JobSignal::Continue => Ok(()),
                };
                match outcome.and_then(|()| restored_screen(&mut terminal, &mut editor, start)) {
                    Ok(update) => Step::Handled(update),
                    Err(error) => return Ok(DriveEnd::failed(editor, error)),
                }
            }
            Step::Damaged => {
                let repaired = session.repair();
                match repaired.and_then(|()| restored_screen(&mut terminal, &mut editor, start)) {
                    Ok(update) => Step::Handled(update),
                    Err(error) => return Ok(DriveEnd::failed(editor, error)),
                }
            }
            Step::Input(event, now) => Step::Handled(
                editor
                    .input(facade_input(event), now)
                    .expect("the standalone editor owns its physical resolver"),
            ),
            Step::Completed(completed) => Step::Handled(
                editor
                    .apply(completed, start.elapsed())
                    .expect("the standalone loop routes its facade completion"),
            ),
            other => other,
        };
        let mut dispatched = dispatch(&mut editor);
        // A key that waits in the terminal now was typed before the open
        // question shows, so it goes to the editor before that frame.
        while editor.question_awaits_frame() {
            let Some(Ok(event)) = events.ready_event().await else {
                break;
            };
            let _ = editor
                .input(facade_input(event), start.elapsed())
                .expect("the standalone editor owns its physical resolver");
            dispatched = match dispatch(&mut editor) {
                WorktreeUpdate::Redraw => WorktreeUpdate::Redraw,
                _ => dispatched,
            };
        }
        match step {
            Step::Handled(update) => {
                if update == WorktreeUpdate::Redraw || dispatched == WorktreeUpdate::Redraw {
                    shape = draw(&mut terminal, session, &editor)?;
                }
                let _ = shape;
            }
            Step::Stop => break,
            Step::Failed(error) => {
                // The error kind decides (D-022): an interrupted read repeats,
                // and every other error ends the editor with its text. The
                // recovery records stay.
                if !read_interrupted(&error) {
                    return Ok(DriveEnd {
                        editor,
                        outcome: Err(EditorError::EventStream(error)),
                    });
                }
            }
            Step::Input(_, _) | Step::Completed(_) | Step::Job(_) | Step::Damaged => {
                unreachable!("input, completed work, and signals are applied above")
            }
        }
    }
    Ok(DriveEnd {
        editor,
        outcome: Ok(()),
    })
}

/// Reports whether a failed read was interrupted and can repeat.
pub(super) fn read_interrupted(error: &TerminalError) -> bool {
    matches!(error, TerminalError::Read(source) if source.kind() == io::ErrorKind::Interrupted)
}

/// The state directory of this user, and why it is not the one that the
/// environment named.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct StateDirectory {
    pub(super) directory: Option<PathBuf>,
    pub(super) warning: Option<&'static str>,
}

/// Returns the directory that holds the editor state of this user.
///
/// The rule follows the XDG base directory specification: an absolute
/// `XDG_STATE_HOME`, else `.local/state` under the home directory. The
/// specification ignores a relative value.
pub(super) fn state_directory(state_home: Option<OsString>, home: Option<&Path>) -> StateDirectory {
    let named = state_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let warning = named
        .as_ref()
        .filter(|path| path.is_relative())
        .map(|_| "XDG_STATE_HOME is not an absolute path; kvim uses ~/.local/state");
    StateDirectory {
        directory: named
            .filter(|path| path.is_absolute())
            .or_else(|| home.map(|home| home.join(".local/state"))),
        warning,
    }
}

fn dispatch(editor: &mut WorktreeEditor) -> WorktreeUpdate {
    let mut update = editor.dispatch();
    while let Some(event) = editor.take_event() {
        if matches!(event, WorktreeEvent::RedrawRequested) {
            update = WorktreeUpdate::Redraw;
        }
    }
    update
}

fn draw<C: TerminalControl>(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    session: &mut TerminalSession<C>,
    editor: &WorktreeEditor,
) -> Result<CursorShape, EditorError> {
    let mut cursor = None;
    terminal
        .draw(|frame| {
            let rendered = editor
                .render(frame.buffer_mut())
                .expect("the terminal frame uses the accepted editor area");
            cursor = Some(rendered);
            if let Some(position) = rendered.position {
                frame.set_cursor_position(position);
            }
        })
        .map_err(EditorError::Draw)?;
    let shape = terminal_shape(cursor.expect("one draw renders one cursor").shape);
    let _ = session.set_cursor_shape(shape);
    Ok(shape)
}

/// Ends the editor and waits for its writes, until `interrupts` reports a
/// request to give them up.
async fn close(mut editor: WorktreeEditor, interrupts: &mut TerminationSource) -> Writes {
    let unconfirmed = editor.take_unconfirmed_writes();
    let closing = editor.close();
    tokio::pin!(closing);
    // Every remaining event is a fact of a committed side effect. The process
    // is exiting, so no observer can use it.
    let waiting = async {
        tokio::select! {
            _ = &mut closing => return,
            () = sleep(WAIT_NOTICE_DELAY) => {}
        }
        // A closed terminal takes no message.
        let _ = writeln!(stderr(), "{EXIT_WAIT_NOTE}");
        let _ = closing.await;
    };
    tokio::select! {
        () = waiting => {}
        () = given_up(interrupts) => {}
    }
    report_unconfirmed(&unconfirmed)
}

/// Completes when a signal asks to give up the last writes.
///
/// `Ctrl-C` and `SIGTERM` come from a person or a supervisor. A closed terminal
/// sends `SIGHUP` on its own, often twice, so `SIGHUP` gives up no write.
pub(super) async fn given_up(terminations: &mut TerminationSource) {
    while terminations.recv().await == TerminationSignal::Hangup {}
}

/// Writes each save and tree change without a confirmed outcome to the normal
/// screen.
fn report_unconfirmed(writes: &[WorktreeUnconfirmedWrite]) -> Writes {
    let mut confirmed = Writes::Confirmed;
    for report in writes.iter().filter_map(WorktreeUnconfirmedWrite::report) {
        confirmed = Writes::Unconfirmed;
        // A closed terminal takes no message.
        let _ = writeln!(stderr(), "kvim: {report}");
    }
    confirmed
}

fn apply_event(event: Option<Result<TerminalEvent, TerminalError>>, now: Duration) -> Step {
    match event {
        Some(Ok(event)) => Step::Input(event, now),
        Some(Err(error)) => Step::Failed(error),
        None => Step::Stop,
    }
}

fn facade_input(event: TerminalEvent) -> WorktreeInput {
    match event {
        TerminalEvent::Key(key) => WorktreeInput::Key(key),
        TerminalEvent::Paste(text) => WorktreeInput::Paste(text),
        TerminalEvent::Pointer(pointer) => WorktreeInput::Pointer(pointer),
        TerminalEvent::Resize { columns, rows } => WorktreeInput::Resize { columns, rows },
        TerminalEvent::FocusGained => WorktreeInput::FocusGained,
        TerminalEvent::Unsupported => WorktreeInput::Unsupported,
    }
}
