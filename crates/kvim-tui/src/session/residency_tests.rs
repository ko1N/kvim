//! Tests for the far commands: the command as a value, its run on a worker,
//! and the one wait of the session.

use std::num::NonZeroU16;

use kvim_core::{BufferBytesMax, NotResident, PAGE_BYTES};
use kvim_editor::{SearchDirection, Viewport};
use kvim_ui::{WindowId, WindowLimits, WindowTree};
use ratatui::layout::Rect;

use super::*;

/// A text of far more than one page: an open bracket, many lines, and its
/// partner on the last line.
fn far_text() -> TextBuffer {
    let mut text = String::from("call(\n");
    for line in 0..4 * PAGE_BYTES / 10 {
        text.push_str(&format!("{line:09}\n"));
    }
    text.push_str("needle)\n");
    TextBuffer::from_text(&text, BufferBytesMax::default()).expect("the test text loads")
}

fn view() -> WindowState {
    let rows = NonZeroU16::new(20).expect("the literal is not zero");
    WindowState::new(Viewport::new(rows, rows))
}

fn state(text: TextBuffer) -> FarState {
    FarState {
        text,
        editing: EditingState::new(),
        view: view(),
        registers: Registers::default(),
    }
}

fn context() -> FarContext {
    FarContext {
        settings: EditorSettings::default(),
        search: None,
        language_indent_width: None,
    }
}

fn run_on(request: &EditRequest, state: &mut FarState) -> TextRead<EditRun> {
    let settings = EditorSettings::default();
    request.run(
        &mut state.editing,
        &mut EditContext {
            buffer: &mut state.text,
            settings: &settings,
            search: None,
            language_indent_width: None,
            registers: &mut state.registers,
        },
        &mut state.view,
    )
}

fn command(command: Command) -> EditRequest {
    EditRequest::Command {
        command,
        count: None,
        auto: AutoIndent::PreviousLine,
        register: None,
    }
}

fn search(text: &str) -> EditRequest {
    EditRequest::Search(
        SearchQuery::new(text, SearchDirection::Forward).expect("the test query is valid"),
    )
}

fn identity() -> (BufferId, WindowId) {
    let tree = WindowTree::new("editor", Rect::new(0, 0, 80, 24), WindowLimits::default());
    (BufferId::new(1), tree.focused_window())
}

#[test]
fn a_search_moves_the_cursor_to_the_next_match() {
    let mut state = state(far_text());

    let run = run_on(&search("0000003"), &mut state).expect("every line is resident");

    assert_eq!(run.outcome, CommandOutcome::Applied);
    assert_eq!(run.transaction, None);
    assert_eq!(state.view.cursor().line().get(), 4);
}

#[test]
fn a_search_without_a_match_keeps_the_cursor() {
    let mut state = state(far_text());

    let run = run_on(&search("absent"), &mut state).expect("every line is resident");

    assert_eq!(run.outcome, CommandOutcome::SearchMissed);
    assert_eq!(state.view.cursor().line().get(), 0);
}

#[test]
fn a_pinned_text_refuses_the_command_that_a_worker_completes() {
    let text = far_text();
    let last = text.line_count() - 1;
    let request = command(Command::MoveLastLine);

    let mut pinned = state(text.clone());
    pinned.text.pin_lines(Some(0..20));
    assert_eq!(run_on(&request, &mut pinned), Err(NotResident));

    let mut commands = FarCommands::default();
    let (buffer, window) = identity();
    commands.start(buffer, window, request, context(), state(text), 1);
    assert!(commands.is_active());
    assert_eq!(commands.name(), Some(Command::MoveLastLine.id()));
    let job = commands.take_job().expect("the command waits for a worker");
    assert!(commands.take_job().is_none(), "one job leaves one time");

    let outcome = commands
        .finish(job.run(&CancellationToken::new()))
        .expect("the result answers the wait");
    let (done, run) = outcome.done.expect("the worker ran the command");
    assert_eq!(run.outcome, CommandOutcome::Applied);
    assert_eq!(done.view.cursor().line().get(), last);
    assert_eq!(outcome.start.view.cursor().line().get(), 0);
    assert!(!commands.is_active());
}

#[test]
fn a_stopped_command_takes_no_result() {
    let mut commands = FarCommands::default();
    let (buffer, window) = identity();
    let request = command(Command::MoveLastLine);
    commands.start(
        buffer,
        window,
        request.clone(),
        context(),
        state(far_text()),
        1,
    );
    let stopped = commands.take_job().expect("the command waits for a worker");

    assert!(commands.stop());
    assert!(!commands.stop(), "nothing waits after the stop");

    // The same command starts again, and the older result arrives late.
    commands.start(buffer, window, request, context(), state(far_text()), 1);
    assert!(
        commands
            .finish(stopped.run(&CancellationToken::new()))
            .is_none()
    );
    assert!(commands.is_active(), "the later command still waits");
}

#[test]
fn a_job_that_was_cancelled_before_its_start_runs_nothing() {
    let mut commands = FarCommands::default();
    let (buffer, window) = identity();
    commands.start(
        buffer,
        window,
        command(Command::MoveLastLine),
        context(),
        state(far_text()),
        1,
    );
    let job = commands.take_job().expect("the command waits for a worker");
    let cancelled = CancellationToken::new();
    cancelled.cancel();

    let outcome = commands
        .finish(job.run(&cancelled))
        .expect("the result answers the wait");

    assert!(outcome.done.is_none());
}
