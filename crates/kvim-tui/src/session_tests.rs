//! Tests for the pure state transitions of the event loop.
//!
//! No test opens a terminal. The session receives normalized events and an
//! elapsed time, so every transition is deterministic.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use tokio_util::sync::CancellationToken;

use kvim_clipboard::ClipboardFailure;
use kvim_core::BufferRevision;
use kvim_core::COPIED_TEXT_BYTES_MAX;
use kvim_editor::Selection;
use kvim_input::{
    BindingScope, Command, CommandLineCommand, EditedLine, Mode, PromptKind, TreePrompt,
};
use kvim_language::{Diagnostic, DiagnosticSeverity, DocumentPosition, LspError, SourceSpan};
use kvim_path::WorktreeRelativePath;
use kvim_runtime::{ProcessOutput, WatchBatch, WatchEvent, WatchKind};
use kvim_settings::{EditorSettings, WHICH_KEY_DELAY_DEFAULT};
use kvim_terminal::{
    CellPosition, Key, KeyCode, PasteText, PointerAction, PointerButton, PointerEvent,
    PointerModifiers, PointerWheel, PointerWheelDirection, TerminalEvent,
};
use kvim_workspace::temp::{DirectorySyncFailure, TempDir, fail_next_save_directory_sync};
use kvim_workspace::{
    BUFFERS_MAX, BufferId, BufferPathUpdate, Candidate, DirectoryIdentity, DirectoryListing,
    DurableOutcome, ExternalChange, FileOperation, FileRequest, FileResult, LinkKind,
    MutationOutcome, Overwrite, PickerKind, PickerRequest, PickerResult, RECOVERY_NAMES_MAX,
    RecoveryBaseline, RecoveryRecord, SaveError, TreeEntry, Truncation, WorkspaceResult,
    recovery_record_path, write_recovery_record,
};

use crate::buffer_view::{WINBAR_ROWS, gutter_cells};
use crate::clipboard::SessionClipboard;
use crate::completion::{CompletionOutcome, LineCompletion};
use crate::embed::{EditorEvent, EditorInstanceId};
use crate::language::Float;
use crate::language::{LanguageRequest, LanguageRequestKind};
use crate::log::LOG_ENTRIES_MAX;
use crate::picker::{PickerState, picker_areas};
use crate::review::ReviewSurface;
use crate::session::recovery::{Change, RecoveryCheckpoint, RecoveryLane};
use crate::session::{
    ConfirmationRequest, ConfirmedAction, FileRequestFailure, HELD_FILE_FULL_NOTE,
    HELD_INPUT_FULL_NOTE, HELD_INPUTS_MAX, HostProbeFailure, MessageLevel, OpenQuestion,
    PromptSeed, RecoveryDecision, RecoveryDecisionError, RecoveryIdentity, RecoveryRefused,
    RecoveryStatus, RecoverySubmissionFailure, Redraw, RunState, Session, YesNo, test_root,
};
use crate::source_change_emphasis::{
    SourceChangeEmphasis, SourceChangeEmphasisRefusal, SourceChangeRange,
};
use crate::source_presentation::{
    SOURCE_PRESENTATION_CONTEXT_ROWS, SourceAnnotation, SourcePresentation,
};
use crate::tree::TREE_TITLE_ROWS;
use kvim_ui::{SidebarSide, WindowId};

pub(super) const NOW: Duration = Duration::ZERO;

fn source_change(path: &str) -> SourceChangeEmphasis {
    SourceChangeEmphasis::new(
        WorktreeRelativePath::new(path).expect("the test path is relative"),
        vec![SourceChangeRange::new(0, 0)],
    )
}

#[test]
fn source_change_generation_uses_max_once_then_refuses_requests() {
    let directory = TempDir::new("source-change-generation-max");
    directory.write("current.rs", "current\n");
    directory.write("next.rs", "next\n");
    let mut session = file_session(&directory.path);
    session.set_source_change_generation_for_test(u64::MAX - 1);

    session
        .emphasize_source_change(source_change("current.rs"))
        .expect("the maximum identity remains available");
    let completion = session
        .take_file_request()
        .expect("the request is queued")
        .run();
    let _ = session.apply_file_result(completion);
    assert_eq!(session.take_source_change_result(), Some(Ok(())));
    assert!(session.source_change_emphasis().is_some());

    assert_eq!(
        session.emphasize_source_change(source_change("next.rs")),
        Err(SourceChangeEmphasisRefusal::Exhausted)
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn source_change_clear_at_exhaustion_removes_emphasis_and_keeps_requests_disabled() {
    let directory = TempDir::new("source-change-clear-exhausted");
    directory.write("current.rs", "current\n");
    let mut session = file_session(&directory.path);
    session.set_source_change_generation_for_test(u64::MAX - 1);
    session
        .emphasize_source_change(source_change("current.rs"))
        .expect("the maximum identity remains available");
    let completion = session
        .take_file_request()
        .expect("the request is queued")
        .run();
    let _ = session.apply_file_result(completion);
    assert!(session.source_change_emphasis().is_some());

    assert_eq!(session.clear_source_change_emphasis(), Redraw::Needed);
    assert!(session.source_change_emphasis().is_none());
    assert_eq!(
        session.emphasize_source_change(source_change("current.rs")),
        Err(SourceChangeEmphasisRefusal::Exhausted)
    );
}

#[test]
fn source_change_exhaustion_and_clear_make_queued_completions_obsolete() {
    for invalidation in ["replacement", "clear"] {
        let directory = TempDir::new(invalidation);
        directory.write("old.rs", "old\n");
        directory.write("new.rs", "new\n");
        let mut session = file_session(&directory.path);
        session.set_source_change_generation_for_test(u64::MAX - 1);
        session
            .emphasize_source_change(source_change("old.rs"))
            .expect("the maximum identity remains available");
        let completion = session
            .take_file_request()
            .expect("the old request is queued")
            .run();

        match invalidation {
            "replacement" => assert_eq!(
                session.emphasize_source_change(source_change("new.rs")),
                Err(SourceChangeEmphasisRefusal::Exhausted)
            ),
            "clear" => assert_eq!(session.clear_source_change_emphasis(), Redraw::Skipped),
            _ => unreachable!("the fixed test table contains both invalidations"),
        }
        let _ = session.apply_file_result(completion);
        assert_eq!(
            session.take_source_change_result(),
            Some(Err(SourceChangeEmphasisRefusal::Obsolete))
        );
        assert!(session.source_change_emphasis().is_none());
    }
}

fn click(column: u16, row: u16) -> TerminalEvent {
    pointer_button(column, row, PointerButton::Left)
}

fn pointer_button(column: u16, row: u16, button: PointerButton) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Press(button),
    ))
}

fn drag(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Drag(PointerButton::Left),
    ))
}

fn release(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Release(PointerButton::Left),
    ))
}

fn release_for(event: &TerminalEvent) -> TerminalEvent {
    let TerminalEvent::Pointer(pointer) = event else {
        panic!("a click helper requires one pointer event");
    };
    release(pointer.position().column(), pointer.position().row())
}

fn motion(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Motion,
    ))
}

fn pointer_action(column: u16, row: u16, action: PointerAction) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        action,
    ))
}

/// Creates one bounded vertical wheel event at a terminal cell.
fn wheel(column: u16, row: u16, direction: PointerWheelDirection) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Wheel(
            PointerWheel::new(direction, 1).expect("one tick is within the event bound"),
        ),
    ))
}

pub(super) fn draw(session: &Session) -> CellBuffer {
    let area = session.area();
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("the test backend never fails");
    terminal
        .draw(|frame| session.render(frame))
        .expect("the test backend never fails");
    terminal.backend().buffer().clone()
}

fn source_presentation_session(lines: &[&str]) -> Session {
    let directory = TempDir::new("source-presentation-session");
    directory.write("presented.rs", &format!("{}\n", lines.join("\n")));
    let mut session = file_session(&directory.path);
    session.open_path(directory.path.join("presented.rs"));
    run_file_request(&mut session);
    session
}

fn source_presentation_split_session(lines: usize) -> (Session, WindowId, WindowId) {
    let directory = TempDir::new("source-presentation-split");
    directory.write("presented.rs", &"line\n".repeat(lines));
    let mut session = file_session(&directory.path);
    session.open_path(directory.path.join("presented.rs"));
    run_file_request(&mut session);
    let left = session.windows().focused_window();
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    (session, left, right)
}

#[test]
fn source_presentation_reserves_a_viewport_row_only_in_its_focused_split() {
    let (mut session, unfocused, focused) = source_presentation_split_session(20);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));

    let focused_height = session
        .windows()
        .viewport(focused)
        .expect("the focused split has a viewport")
        .height_rows()
        .get();
    let unfocused_height = session
        .windows()
        .viewport(unfocused)
        .expect("the unfocused split has a viewport")
        .height_rows()
        .get();
    assert_eq!(
        unfocused_height,
        focused_height + 1,
        "only the focused split reserves the presentation panel row"
    );
}

#[test]
fn source_presentation_navigation_keeps_a_range_that_fits_the_reduced_viewport_visible() {
    const LINES: usize = 40;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    // The panel row reduces the source rows, so the installed presentation
    // itself reports the height that the range must exactly fill.
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "probe".to_owned())],
    ));
    let window = session.windows().focused_window();
    let rows = usize::from(
        session
            .windows()
            .viewport(window)
            .expect("the focused window has a viewport")
            .height_rows()
            .get(),
    );
    let first = LINES / 2;
    let last = first + rows - 1;
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(0, 0, "first".to_owned()),
            SourceAnnotation::new(first, last, "second".to_owned()),
        ],
    ));

    session
        .next_source_annotation()
        .expect("the second annotation exists");

    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window has a viewport");
    assert_eq!(
        usize::from(viewport.height_rows().get()),
        rows,
        "the panel row keeps the reduced source height"
    );
    assert_eq!(session.cursor().line().get(), first);
    assert!(
        viewport.first_line() <= first,
        "the start of the range stays visible"
    );
    assert!(
        last < viewport.first_line() + rows,
        "the viewport must include the selected range endpoint"
    );
}

#[test]
fn source_presentation_navigation_keeps_context_above_a_range_taller_than_the_viewport() {
    const LINES: usize = 40;
    let first = LINES / 2;
    let last = LINES - 1;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(0, 0, "first".to_owned()),
            SourceAnnotation::new(first, last, "second".to_owned()),
        ],
    ));

    session
        .next_source_annotation()
        .expect("the second annotation exists");

    let window = session.windows().focused_window();
    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window has a viewport");
    let rows = usize::from(viewport.height_rows().get());
    assert!(
        last - first + 1 > rows,
        "the test range must be taller than the viewport"
    );
    assert_eq!(session.cursor().line().get(), first);
    assert_eq!(
        first - viewport.first_line(),
        SOURCE_PRESENTATION_CONTEXT_ROWS,
        "a range that no offset can fit keeps its context rows"
    );
}

#[test]
fn source_annotation_commands_dispatch_without_wrapping_and_place_the_viewport() {
    const LINES: usize = 20;
    let start = SOURCE_PRESENTATION_CONTEXT_ROWS - 1;
    let middle = LINES / 2;
    let end = LINES - 1;
    let mut session = source_presentation_session(&["line"; LINES]);
    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the test geometry is valid");
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![
            SourceAnnotation::new(start, start, "start".to_owned()),
            SourceAnnotation::new(middle, middle, "middle".to_owned()),
            SourceAnnotation::new(end, end, "end".to_owned()),
        ],
    ));
    let _ = session.clear_message();
    let window = session.windows().focused_window();
    let rows = usize::from(
        session
            .windows()
            .viewport(window)
            .expect("the focused window has a viewport")
            .height_rows()
            .get(),
    );
    assert!(
        rows > SOURCE_PRESENTATION_CONTEXT_ROWS && rows < LINES - middle,
        "the test geometry must hold the context rows and still clamp at the file end"
    );

    assert_eq!(
        first_line(&session, window),
        0,
        "an annotation above the context rows shows the file start"
    );
    assert_eq!(session.cursor().line().get(), start);
    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Skipped,
        "the first annotation refuses a previous step"
    );
    assert_eq!(
        session
            .source_presentation()
            .expect("the presentation remains installed")
            .selected_index(),
        0
    );

    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        middle - first_line(&session, window),
        SOURCE_PRESENTATION_CONTEXT_ROWS
    );
    assert_eq!(session.cursor().line().get(), middle);

    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        first_line(&session, window),
        LINES - rows,
        "the file end clamps the reveal to the last full viewport"
    );
    assert!(
        end - first_line(&session, window) > SOURCE_PRESENTATION_CONTEXT_ROWS,
        "the clamp puts the annotation below the context rule"
    );
    assert_eq!(session.cursor().line().get(), end);
    assert_eq!(
        session.dispatch_command(Command::NextSourceAnnotation, None, None, None),
        Redraw::Skipped,
        "the last annotation refuses a next step"
    );
    assert_eq!(first_line(&session, window), LINES - rows);
    assert_eq!(session.cursor().line().get(), end);

    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(
        middle - first_line(&session, window),
        SOURCE_PRESENTATION_CONTEXT_ROWS
    );
    assert_eq!(session.cursor().line().get(), middle);
    assert_eq!(
        session.dispatch_command(Command::PreviousSourceAnnotation, None, None, None),
        Redraw::Needed
    );
    assert_eq!(first_line(&session, window), 0);
    assert_eq!(session.cursor().line().get(), start);
}

#[test]
fn source_presentation_panel_press_leaves_the_cursor_and_selection_unchanged() {
    let mut session = source_presentation_session(&["first", "second"]);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));
    let window = session.windows().focused_window();
    let area = session
        .windows()
        .layout()
        .area(window)
        .expect("the focused window is visible");
    let before_cursor = session.cursor();

    assert_eq!(
        session.handle_event(click(area.x, area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before_cursor);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());
}

#[test]
fn source_presentation_panel_drag_ends_without_selecting_a_hidden_row() {
    let mut session = source_presentation_session(&["first", "second"]);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("presented.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(0, 0, "message".to_owned())],
    ));
    let window = session.windows().focused_window();
    let area = session
        .windows()
        .layout()
        .area(window)
        .expect("the focused window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let source_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, source_row), NOW);
    let before_cursor = session.cursor();

    assert_eq!(
        session.handle_event(drag(x, area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before_cursor);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());
}

#[test]
fn buffer_drag_selects_forward_and_reverse_and_release_keeps_visual_mode() {
    let mut session = with_text(&["alpha beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x.saturating_add(1), y), NOW);
    assert_eq!(
        session.handle_event(drag(x.saturating_add(4), y), NOW),
        Redraw::Needed
    );
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (1, 5));
    assert_eq!(
        session.handle_event(release(x.saturating_add(4), y), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (1, 5));

    press_code(&mut session, KeyCode::Esc);
    let _ = session.handle_event(click(x.saturating_add(4), y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(1), y), NOW);
    assert_eq!(character_selection(&session), (1, 5));
}

#[test]
fn plain_buffer_click_cancels_visual_and_a_later_drag_starts_a_fresh_selection() {
    let mut session = with_text(&["alpha beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(3), y), NOW);
    assert_eq!(session.mode(), Mode::Visual);

    let _ = session.handle_event(click(x.saturating_add(5), y), NOW);
    assert_eq!(session.mode(), Mode::Normal);
    assert!(selection(&session).is_none());

    let _ = session.handle_event(drag(x.saturating_add(7), y), NOW);
    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(character_selection(&session), (5, 8));
}

#[test]
fn escape_and_control_c_exit_visual_immediately_after_pointer_drag() {
    for cancel in [Key::plain(KeyCode::Esc), Key::ctrl(KeyCode::Char('c'))] {
        let mut session = with_text(&["alpha beta"]);
        let area = session
            .windows
            .layout()
            .area(session.windows.focused_window())
            .expect("the window is visible");
        let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
        let x = area.x.saturating_add(gutter);
        let y = area.y.saturating_add(WINBAR_ROWS);

        let _ = session.handle_event(click(x, y), NOW);
        let _ = session.handle_event(drag(x.saturating_add(3), y), NOW);
        let _ = session.handle_event(release(x.saturating_add(3), y), NOW);
        assert_eq!(session.mode(), Mode::Visual);
        assert_eq!(
            session.input_context().scope,
            BindingScope::Mode(Mode::Visual)
        );

        let _ = session.handle_event(TerminalEvent::Key(cancel), NOW);
        assert_eq!(session.mode(), Mode::Normal);
        assert!(selection(&session).is_none());
    }
}

#[test]
fn buffer_drag_maps_both_wide_glyph_cells_and_clamps_outside_text() {
    let mut session = with_text(&["a界z"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x.saturating_add(1), y), NOW);
    assert_eq!(session.cursor().column().get(), 1);
    let _ = session.handle_event(drag(x.saturating_add(2), y), NOW);
    assert_eq!(session.cursor().column().get(), 1);
    let _ = session.handle_event(drag(u16::MAX, y), NOW);
    assert_eq!(session.cursor().column().get(), 2);
}

#[test]
fn edge_drag_scrolls_once_by_the_configured_bound() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);

    let before = first_line(&session, window);
    assert_eq!(
        session.handle_event(drag(x, area.bottom()), NOW),
        Redraw::Needed
    );
    assert_eq!(
        first_line(&session, window).saturating_sub(before),
        usize::from(session.settings.mouse.scroll_rows)
    );
}

#[test]
fn a_wheel_scrolls_during_a_buffer_drag_and_keeps_the_selection_updating() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);

    let before = first_line(&session, window);
    let _ = session.handle_event(wheel(x, y, PointerWheelDirection::Down), NOW);
    assert!(first_line(&session, window) > before, "the wheel scrolls");

    let _ = session.handle_event(drag(x, y.saturating_add(2)), NOW);
    assert_eq!(session.mode(), Mode::Visual);
    assert!(selection(&session).is_some());
    assert!(
        session.cursor().line().get() > 0,
        "the drag after the wheel moved the cursor"
    );
}

#[test]
fn buffer_drag_updates_only_its_captured_split() {
    let (mut session, left, right) = split_session(20);
    let right_before = session
        .windows
        .state(right)
        .expect("the right split has state");
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the left split is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.handle_event(drag(x, y.saturating_add(3)), NOW);

    assert_eq!(session.windows.state(right), Some(right_before));
    assert_eq!(cursor_line(&session, left), 3);
}

#[test]
fn drag_capture_cancels_on_non_pointer_input_resize_and_overlay_change() {
    let cancellation_events = [
        TerminalEvent::Key(Key::plain(KeyCode::Char('j'))),
        TerminalEvent::Paste(PasteText::new("x").expect("the paste is bounded")),
        TerminalEvent::Unsupported,
        TerminalEvent::Resize {
            columns: 61,
            rows: 20,
        },
    ];
    for event in cancellation_events {
        let mut session = with_text(&["alpha", "beta"]);
        let area = session
            .windows
            .layout()
            .area(session.windows.focused_window())
            .expect("the window is visible");
        let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
        let x = area.x.saturating_add(gutter);
        let y = area.y.saturating_add(WINBAR_ROWS);
        let _ = session.handle_event(click(x, y), NOW);
        let _ = session.handle_event(event, NOW);
        let before = session.cursor();
        let _ = session.handle_event(drag(x, y.saturating_add(1)), NOW);
        assert_eq!(session.cursor(), before);
    }

    let mut session = with_text(&["alpha", "beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    session.picker = Some(PickerState::open(
        PickerKind::Buffers,
        test_root(workspace_root()),
        Vec::new(),
    ));
    let before = session.cursor();
    let _ = session.handle_event(drag(x, y.saturating_add(1)), NOW);
    assert_eq!(session.cursor(), before);

    let mut session = with_text(&["alpha", "beta"]);
    let area = session
        .windows
        .layout()
        .area(session.windows.focused_window())
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    let _ = session.open_prompt(PromptKind::CommandLine);
    let completion = LineCompletion::open(
        "",
        vec!["first".to_owned(), "second".to_owned()],
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let before = session.cursor();
    assert_eq!(
        session.handle_event(drag(x, y.saturating_add(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn drag_capture_cancels_when_its_window_is_lost() {
    let (mut session, left, _) = split_session(20);
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the left split is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(x, y), NOW);
    assert!(matches!(
        session.windows.close_focused(),
        kvim_ui::CloseOutcome::Closed(_)
    ));
    let before = session.cursor();

    assert_eq!(
        session.handle_event(drag(x, y.saturating_add(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn drag_without_press_and_release_without_press_are_inert() {
    let mut session = with_text(&["alpha", "beta"]);
    let before = session.cursor();
    assert_eq!(session.handle_event(drag(10, 3), NOW), Redraw::Skipped);
    assert_eq!(session.handle_event(release(10, 3), NOW), Redraw::Skipped);
    assert_eq!(session.cursor(), before);
    assert_eq!(session.mode(), Mode::Normal);
}

/// Returns the published vertical border of one split session.
fn vertical_border(session: &Session) -> kvim_ui::BorderPlacement {
    *session
        .windows
        .layout()
        .borders()
        .iter()
        .find(|placement| placement.orientation() == kvim_ui::Orientation::Vertical)
        .expect("the split publishes one vertical border")
}

#[test]
fn a_border_drag_moves_the_edge_and_keeps_the_focus_and_the_cursor() {
    let (mut session, left, right) = split_session(20);
    let focused = session.windows.focused_region();
    let cursor = session.cursor();
    let border = vertical_border(&session);
    let column = border.area().x;
    let row = border.area().y + 5;

    // The press holds the border, so it selects nothing and focuses nothing.
    assert_eq!(
        session.handle_event(click(column, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.cursor(), cursor);

    // The border follows the pointer, and the panes across it give up the
    // cells.
    assert_eq!(
        session.handle_event(drag(column + 6, row), NOW),
        Redraw::Needed
    );
    let left_width = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible")
        .width;
    let right_width = session
        .windows
        .layout()
        .area(right)
        .expect("the split is visible")
        .width;
    assert_eq!(left_width, 46);
    assert_eq!(right_width, 34);
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.cursor(), cursor);
    assert_eq!(
        session.mode(),
        Mode::Normal,
        "a border drag starts no selection"
    );

    // The border keeps following the pointer back, without a drift.
    assert_eq!(session.handle_event(drag(column, row), NOW), Redraw::Needed);
    assert_eq!(
        session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width,
        40
    );
}

#[test]
fn a_border_drag_ends_at_the_release_and_a_later_drag_is_inert() {
    let (mut session, left, _right) = split_session(20);
    let border = vertical_border(&session);
    let column = border.area().x;
    let row = border.area().y + 5;

    session.handle_event(click(column, row), NOW);
    session.handle_event(drag(column + 4, row), NOW);
    assert_eq!(
        session.handle_event(release(column + 4, row), NOW),
        Redraw::Skipped
    );
    let width = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible")
        .width;

    assert_eq!(
        session.handle_event(drag(column + 12, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width,
        width,
        "a drag without a press moves no border"
    );
}

#[test]
fn a_key_and_a_terminal_resize_each_cancel_a_border_drag() {
    for cancel in [
        TerminalEvent::Key(Key::plain(KeyCode::Esc)),
        TerminalEvent::Resize {
            columns: 80,
            rows: 24,
        },
    ] {
        let (mut session, left, _right) = split_session(20);
        let border = vertical_border(&session);
        let column = border.area().x;
        let row = border.area().y + 5;
        session.handle_event(click(column, row), NOW);
        session.handle_event(cancel.clone(), NOW);
        let width = session
            .windows
            .layout()
            .area(left)
            .expect("the split is visible")
            .width;

        assert_eq!(
            session.handle_event(drag(column + 8, row), NOW),
            Redraw::Skipped
        );
        assert_eq!(
            session
                .windows
                .layout()
                .area(left)
                .expect("the split is visible")
                .width,
            width,
            "the cancelled capture moves no border"
        );
    }
}

#[test]
fn a_drag_on_the_sidebar_border_resizes_the_sidebar() {
    let mut session = sidebar_session(&["alpha.rs", "beta.rs"]);
    let sidebar = session.tree_region.expect("the sidebar is visible");
    let before = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    let selected = session.tree.selected_entry_name();
    // The border is the last column of the pane left of the sidebar.
    let column = before.x - 1;
    let row = before.y + 2;

    session.handle_event(click(column, row), NOW);
    assert_eq!(
        session.handle_event(drag(column - 5, row), NOW),
        Redraw::Needed
    );
    let after = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    assert_eq!(after.width, before.width + 5);
    assert_eq!(after.x, before.x - 5);
    assert_eq!(
        session.tree.selected_entry_name(),
        selected,
        "a border drag selects no entry"
    );
}

#[test]
fn a_press_on_a_border_intersection_follows_the_first_movement() {
    // The left pane holds a horizontal split, so its border row crosses the
    // vertical border column of the outer split.
    let (mut session, left, right) = split_session(20);
    press_ctrl(&mut session, 'h');
    assert_eq!(session.windows.focused_window(), left);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let lower = session.windows.focused_window();

    let vertical = vertical_border(&session);
    let horizontal = *session
        .windows
        .layout()
        .borders()
        .iter()
        .find(|placement| placement.orientation() == kvim_ui::Orientation::Horizontal)
        .expect("the second split publishes one horizontal border");
    let column = vertical.area().x;
    let row = horizontal.area().y;
    assert!(
        kvim_ui::contains_cell(horizontal.area(), kvim_ui::Cell::new(column, row)),
        "the two borders cross at one cell"
    );

    // A movement along the columns names the vertical border, so the row edge
    // of the lower pane stays where it is.
    let lower_height = session
        .windows
        .layout()
        .area(lower)
        .expect("the split is visible")
        .height;
    session.handle_event(click(column, row), NOW);
    assert_eq!(
        session.handle_event(drag(column + 5, row + 1), NOW),
        Redraw::Needed
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(right)
            .expect("the split is visible")
            .width,
        35
    );
    assert_eq!(
        session
            .windows
            .layout()
            .area(lower)
            .expect("the split is visible")
            .height,
        lower_height,
        "the movement chose the vertical border alone"
    );
}

#[test]
fn left_click_focuses_only_the_target_split_and_places_its_cursor() {
    let (mut session, left, right) = split_session(20);
    let area = session
        .windows
        .layout()
        .area(left)
        .expect("the split is visible");
    let row = area.y.saturating_add(WINBAR_ROWS).saturating_add(3);
    assert_eq!(
        session.handle_event(click(area.x, row), NOW),
        Redraw::Needed
    );
    assert_eq!(session.windows.focused_window(), left);
    assert_eq!(cursor_line(&session, left), 3);
    assert_eq!(cursor_line(&session, right), 0);
}

#[test]
fn buffer_click_maps_gutter_tabs_wide_glyphs_horizontal_offset_and_line_end() {
    let mut session = with_text(&[
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
        "\t界x",
    ]);
    let window = session.windows.focused_window();
    type_keys(&mut session, "55l");
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    assert!(
        session.windows.state(window).unwrap().left_column() > 0,
        "the long first line establishes a horizontal viewport offset"
    );
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let text_x = area.x.saturating_add(gutter);
    let first_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(click(text_x, first_row), NOW);
    assert!(session.cursor().column().get() > 0);

    let row = first_row.saturating_add(1);
    let _ = session.handle_event(click(area.x, row), NOW);

    for (column, expected) in [
        (area.x, 0),
        (text_x.saturating_add(2), 0),
        (text_x.saturating_add(4), 1),
        (text_x.saturating_add(5), 1),
        (text_x.saturating_add(20), 2),
    ] {
        let _ = session.handle_event(click(column, row), NOW);
        assert_eq!(session.cursor().column().get(), expected, "cell {column}");
    }
}

#[test]
fn sidebar_click_selects_once_and_activates_the_same_row_twice() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "clicked.rs".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    press_ctrl(&mut session, 'h');
    let sidebar = session.tree_region.expect("the sidebar is visible");
    let area = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    let event = click(area.x, area.y.saturating_add(TREE_TITLE_ROWS));

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    assert_eq!(
        session.handle_event(release_for(&event), Duration::from_millis(50)),
        Redraw::Skipped
    );
    let TerminalEvent::Pointer(pointer) = &event else {
        panic!("the sidebar click is one pointer event");
    };
    let _ = session.handle_event(
        motion(pointer.position().column(), pointer.position().row()),
        Duration::from_millis(75),
    );
    assert_eq!(session.windows.focused_region(), sidebar);
    assert_eq!(
        session.tree.selected_entry_name().as_deref(),
        Some("clicked.rs")
    );
    assert!(
        session.take_file_request().is_none(),
        "one click does not activate"
    );

    assert_eq!(
        session.handle_event(event.clone(), Duration::from_millis(100)),
        Redraw::Needed
    );
    let _ = session.handle_event(release_for(&event), Duration::from_millis(150));
    assert_ne!(session.windows.focused_region(), sidebar);
    assert!(
        session.take_file_request().is_some(),
        "the second click opens the file"
    );
}

#[test]
fn sidebar_double_click_toggles_a_directory_and_ignores_its_stale_read() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let directory = root.join("docs");
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "docs".to_owned(),
                kind: kvim_workspace::EntryKind::Directory,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    press_ctrl(&mut session, 'h');
    let event = sidebar_first_entry_click(&session);

    let _ = session.handle_event(event.clone(), NOW);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(50));
    let _ = session.handle_event(event.clone(), Duration::from_millis(100));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(150));
    assert!(matches!(
        session
            .tree
            .tree()
            .selected_row()
            .and_then(|row| row.kind()),
        Some(kvim_workspace::EntryKind::Directory)
    ));
    assert!(session.take_workspace_request().is_some());

    let _ = session.handle_event(event.clone(), Duration::from_millis(200));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(250));
    let _ = session.handle_event(event.clone(), Duration::from_millis(300));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(350));
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: directory.clone(),
        outcome: Ok(DirectoryListing {
            path: directory.clone(),
            identity: DirectoryIdentity::Relative(
                WorktreeRelativePath::new("docs").expect("the fixture path is valid"),
            ),
            entries: vec![TreeEntry {
                name: "guide.md".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });

    assert_eq!(session.tree.tree().rows().len(), 1);
    assert!(
        session.take_workspace_request().is_none(),
        "collapsing a pending directory queues no duplicate read"
    );

    let event = sidebar_first_entry_click(&session);
    let _ = session.handle_event(event.clone(), Duration::from_millis(400));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(450));
    let _ = session.handle_event(event.clone(), Duration::from_millis(500));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(550));
    assert!(session.take_workspace_request().is_some());
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: directory.clone(),
        outcome: Ok(DirectoryListing {
            path: directory,
            identity: DirectoryIdentity::Relative(
                WorktreeRelativePath::new("docs").expect("the fixture path is valid"),
            ),
            entries: vec![TreeEntry {
                name: "guide.md".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });
    assert_eq!(session.tree.tree().rows().len(), 2);

    let _ = session.handle_event(event.clone(), Duration::from_millis(600));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(650));
    let _ = session.handle_event(event.clone(), Duration::from_millis(700));
    let _ = session.handle_event(release_for(&event), Duration::from_millis(750));
    assert_eq!(session.tree.tree().rows().len(), 1);
}

#[test]
fn sidebar_double_click_requires_consecutive_left_clicks() {
    for intervening in [
        TerminalEvent::Key(Key::plain(KeyCode::Char('j'))),
        wheel(0, 0, PointerWheelDirection::Down),
        drag(0, 0),
    ] {
        let mut session = sidebar_session(&["clicked.rs"]);
        let event = sidebar_first_entry_click(&session);

        assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
        let _ = session.handle_event(release_for(&event), Duration::from_millis(25));
        let _ = session.handle_event(intervening, Duration::from_millis(50));
        assert_eq!(
            session.handle_event(event, Duration::from_millis(100)),
            Redraw::Needed
        );
        assert!(
            session.take_file_request().is_none(),
            "an intervening input cancels the pending sidebar click"
        );
    }
}

#[test]
fn sidebar_release_over_a_different_cell_cancels_activation() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);
    let TerminalEvent::Pointer(pointer) = &event else {
        panic!("the sidebar click is one pointer event");
    };

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(
        release(
            pointer.position().column().saturating_add(1),
            pointer.position().row(),
        ),
        Duration::from_millis(50),
    );
    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn sidebar_double_click_requires_a_release_between_presses() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);

    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert!(
        session.take_file_request().is_none(),
        "two press reports are not one physical double-click"
    );
}

#[test]
fn sidebar_double_click_requires_the_same_stable_entry() {
    let mut session = sidebar_session(&["alpha.rs", "beta.rs"]);
    let event = sidebar_first_entry_click(&session);
    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(50));

    let root = workspace_root();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: vec![TreeEntry {
                name: "beta.rs".to_owned(),
                kind: kvim_workspace::EntryKind::File,
                link: LinkKind::Direct,
            }],
            truncation: Truncation::Complete,
        }),
    });

    assert_eq!(
        session.handle_event(event, Duration::from_millis(100)),
        Redraw::Needed
    );
    assert_eq!(
        session.tree.selected_entry_name().as_deref(),
        Some("beta.rs")
    );
    assert!(
        session.take_file_request().is_none(),
        "a changed entry at the rendered row cannot activate the first entry"
    );
}

#[test]
fn sidebar_click_after_the_interval_selects_without_activation() {
    let mut session = sidebar_session(&["clicked.rs"]);
    let event = sidebar_first_entry_click(&session);
    assert_eq!(session.handle_event(event.clone(), NOW), Redraw::Needed);
    let _ = session.handle_event(release_for(&event), Duration::from_millis(1));
    let after_interval = session.settings.mouse.double_click_interval + Duration::from_millis(1);

    assert_eq!(session.handle_event(event, after_interval), Redraw::Needed);
    assert!(session.take_file_request().is_none());
    assert_eq!(
        session.tree.selected_entry_name().as_deref(),
        Some("clicked.rs")
    );
}

#[test]
fn buffer_click_maps_the_visible_row_through_the_scrolled_viewport() {
    let text = (0..40)
        .map(|index| format!("line-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut session = session(80, 10);
    press(&mut session, 'i');
    let _ = session.handle_event(
        TerminalEvent::Paste(PasteText::new(&text).expect("the fixture text is bounded")),
        NOW,
    );
    press_code(&mut session, KeyCode::Esc);
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let text_row = area.y.saturating_add(WINBAR_ROWS);
    let _ = session.handle_event(wheel(area.x, text_row, PointerWheelDirection::Down), NOW);
    let first = first_line(&session, window);
    assert!(
        first > 0,
        "the wheel establishes a vertically scrolled viewport"
    );

    assert_eq!(
        session.handle_event(click(area.x, text_row), Duration::from_millis(1)),
        Redraw::Needed
    );
    assert_eq!(session.cursor().line().get(), first);
}

#[test]
fn completion_click_selects_its_row_and_does_not_reach_the_buffer() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    press(&mut session, ':');
    let completion = LineCompletion::open(
        "",
        vec!["first".to_owned(), "second".to_owned()],
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let before = session.cursor();
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    assert_eq!(
        session.handle_event(click(layout.area.x, layout.area.y.saturating_add(1)), NOW),
        Redraw::Needed
    );
    assert_eq!(prompt_text(&session), "second");
    assert_eq!(session.cursor(), before);
}

#[test]
fn completion_click_on_the_overflow_note_is_ignored() {
    let mut session = session(80, 10);
    press(&mut session, ':');
    let completion = LineCompletion::open(
        "",
        (0..12)
            .map(|index| format!("candidate-{index:02}"))
            .collect(),
        64,
        crate::completion::CompletionCycle::Next,
    )
    .expect("the fixture opens a completion");
    session.prompt.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let layout = session
        .completion_layout()
        .expect("the completion is visible");
    assert!(layout.hidden, "the final row is the overflow note");
    let selected = session
        .prompt
        .as_ref()
        .unwrap()
        .completion
        .as_ref()
        .unwrap()
        .selected_row();
    let text = prompt_text(&session);

    assert_eq!(
        session.handle_event(click(layout.area.x, layout.area.bottom() - 1), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session
            .prompt
            .as_ref()
            .unwrap()
            .completion
            .as_ref()
            .unwrap()
            .selected_row(),
        selected
    );
    assert_eq!(prompt_text(&session), text);
}

#[test]
fn picker_click_on_an_empty_result_row_is_ignored() {
    let mut session = with_text(&["alpha", "beta"]);
    let root = test_root(workspace_root());
    let candidates = (0..2)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index}.rs")).unwrap(),
            )
        })
        .collect();
    session.picker = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let area = picker_areas(session.area).results;
    let selected = session.picker.as_ref().unwrap().picker().selected_row();

    assert_eq!(
        session.handle_event(click(area.x, area.y.saturating_add(3)), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session.picker.as_ref().unwrap().picker().selected_row(),
        selected
    );
}

#[test]
fn picker_click_selects_the_clicked_result_without_reaching_the_buffer() {
    let mut session = with_text(&["alpha", "beta"]);
    let root = test_root(workspace_root());
    let candidates = (0..4)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index}.rs"))
                    .expect("the fixture path is valid"),
            )
        })
        .collect();
    session.picker = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let before = session.cursor();
    let area = picker_areas(session.area).results;

    assert_eq!(
        session.handle_event(click(area.x, area.y.saturating_add(2)), NOW),
        Redraw::Needed
    );
    assert_eq!(
        session
            .picker
            .as_ref()
            .and_then(|picker| picker.picker().selected_row()),
        Some(2)
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn decorative_float_passes_click_through_to_the_buffer() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    session.float = Some(Float::text("note", "decoration"));
    assert_eq!(session.handle_event(click(10, 4), NOW), Redraw::Needed);
    assert_eq!(
        session.cursor().line().get(),
        3.min(session.buffer().line_count() - 1)
    );
    assert!(
        session.float.is_some(),
        "pointer input keeps decoration open"
    );
}

#[test]
fn chrome_and_unsupported_pointer_buttons_do_nothing() {
    let mut session = with_text(&["alpha"]);
    let before = session.cursor();
    assert_eq!(
        session.handle_event(click(1, session.area.bottom().saturating_sub(1)), NOW),
        Redraw::Skipped
    );
    assert_eq!(
        session.handle_event(pointer_button(10, 3, PointerButton::Right), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.cursor(), before);
}

#[test]
fn wheel_scrolls_the_hovered_buffer_without_resolving_pending_keys() {
    let mut session = session(80, 12);
    press(&mut session, 'i');
    let text = "line\n".repeat(100);
    session.handle_event(
        TerminalEvent::Paste(PasteText::new(&text).expect("the test paste is bounded")),
        NOW,
    );
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, 'g');
    press(&mut session, 'g');
    press(&mut session, 'g');
    let pending = session.resolver.which_key(NOW);
    let wheel = wheel(10, 2, PointerWheelDirection::Down);
    assert_eq!(session.handle_event(wheel, NOW), Redraw::Needed);
    assert_eq!(session.resolver.which_key(NOW), pending);
    let window = session.windows.focused_window();
    assert_eq!(
        session
            .windows
            .viewport(window)
            .map(|view| view.first_line()),
        Some(3)
    );
}

#[test]
fn wheel_over_file_sidebar_scrolls_without_focus_or_selection_change() {
    let mut session = session(80, 10);
    let root = workspace_root();
    let entries = (0..20)
        .map(|index| TreeEntry {
            name: format!("file-{index:02}.rs"),
            kind: kvim_workspace::EntryKind::File,
            link: LinkKind::Direct,
        })
        .collect();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries,
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    let focused = session.windows.focused_region();
    let selected = session.tree.selected_entry_name();
    let before = session.tree.view().first_line();
    let frame_before = draw(&session);
    let area = session
        .tree_region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");

    assert_eq!(
        session.handle_event(
            wheel(
                area.x,
                area.y.saturating_add(1),
                PointerWheelDirection::Down
            ),
            NOW,
        ),
        Redraw::Needed
    );
    assert_eq!(session.windows.focused_region(), focused);
    assert_eq!(session.tree.selected_entry_name(), selected);
    assert!(session.tree.view().first_line() > before);
    let frame_after = draw(&session);
    assert_ne!(
        frame_after, frame_before,
        "the first frame after the wheel must show the new sidebar window"
    );
}

#[test]
fn sidebar_wheel_stays_at_bottom_through_time_only_frames_then_selection_reconciles() {
    let names: Vec<String> = (0..32).map(|index| format!("file-{index:02}.rs")).collect();
    let entry_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut session = sidebar_session(&entry_refs);
    session.float = Some(Float::text("note", "decorative overlay"));
    let area = session
        .tree_region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");
    let height = u32::from(area.height.saturating_sub(TREE_TITLE_ROWS));
    let expected_bottom = session.tree.view().total_lines().saturating_sub(height);

    for _ in 0..32 {
        let _ = session.handle_event(
            wheel(
                area.x,
                area.y.saturating_add(TREE_TITLE_ROWS),
                PointerWheelDirection::Down,
            ),
            NOW,
        );
    }
    assert_eq!(session.tree.view().first_line(), expected_bottom);

    for frame in 1..=4 {
        let first_line = session.tree.view().first_line();
        let _ = session.tick(Duration::from_millis(frame));
        assert_eq!(
            session.tree.view().first_line(),
            first_line,
            "an unrelated animated frame must not reclaim the directly scrolled viewport"
        );
    }

    session
        .tree
        .move_selection(crate::tree::TreeMotion::Down(1));
    let _ = session.tick(Duration::from_millis(5));
    let first_line = session.tree.view().first_line();
    let selected = session
        .tree
        .view()
        .selected_index()
        .expect("the tree selects a row");
    assert!(selected >= usize::try_from(first_line).expect("viewport lines fit usize"));
    assert!(
        selected
            < usize::try_from(first_line.saturating_add(height)).expect("viewport lines fit usize"),
        "keyboard selection returns ownership to the scroll-margin reconciliation"
    );
}
#[test]
fn wheel_inside_picker_results_scrolls_without_changing_selection() {
    let mut session = session(80, 10);
    let root = test_root(workspace_root());
    let candidates = (0..20)
        .map(|index| {
            Candidate::file(
                &root,
                WorktreeRelativePath::new(format!("file-{index:02}.rs"))
                    .expect("the fixture path is valid"),
            )
        })
        .collect();
    session.picker = Some(PickerState::open(PickerKind::Buffers, root, candidates));
    let _ = session.open_prompt(PromptKind::Picker);
    session.reconcile_picker();
    let selected = session
        .picker
        .as_ref()
        .and_then(|picker| picker.picker().selected_row());
    let prompt = prompt_text(&session);
    let area = picker_areas(session.area).results;

    assert_eq!(
        session.handle_event(wheel(area.x, area.y, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    let picker = session.picker.as_ref().expect("the picker stays open");
    assert_eq!(picker.picker().selected_row(), selected);
    assert_eq!(prompt_text(&session), prompt);
    assert!(picker.first_row() > 0);
}

#[test]
fn both_picker_close_keys_clear_the_picker_and_its_prompt() {
    // The picker reads its keys through the prompt, so `Esc` and `<C-c>` must
    // close both surfaces together. See `add_picker_bindings` in `kvim-input`.
    let open_picker = || {
        let mut session = session(80, 12);
        session.picker = Some(PickerState::open(
            PickerKind::Buffers,
            test_root(workspace_root()),
            Vec::new(),
        ));
        let _ = session.open_prompt(PromptKind::Picker);
        session.reconcile_picker();
        assert!(session.picker.is_some(), "the fixture opens the picker");
        assert!(session.prompt.is_some(), "the fixture opens the prompt");
        session
    };

    let mut escaped = open_picker();
    assert_eq!(press_code(&mut escaped, KeyCode::Esc), Redraw::Needed);
    assert!(escaped.picker.is_none(), "`Esc` closes the picker");
    assert!(escaped.prompt.is_none(), "`Esc` closes the picker prompt");

    let mut cancelled = open_picker();
    assert_eq!(press_ctrl(&mut cancelled, 'c'), Redraw::Needed);
    assert!(cancelled.picker.is_none(), "`<C-c>` closes the picker");
    assert!(
        cancelled.prompt.is_none(),
        "`<C-c>` closes the picker prompt"
    );
}

#[test]
fn wheel_inside_completion_scrolls_without_changing_candidate_or_prompt() {
    let mut session = session(80, 12);
    press(&mut session, ':');
    let candidates = (0..12)
        .map(|index| format!("candidate-{index:02}"))
        .collect();
    let completion =
        LineCompletion::open("", candidates, 64, crate::completion::CompletionCycle::Next)
            .expect("the fixture opens a completion");
    let prompt = session.prompt.as_mut().expect("the command line is open");
    let _ = prompt.line.write(completion.selected().to_owned());
    prompt.completion = Some(completion);
    session.reconcile_completion();
    let selected = session
        .prompt
        .as_ref()
        .unwrap()
        .completion
        .as_ref()
        .unwrap()
        .selected_row();
    let text = prompt_text(&session);
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    assert_eq!(
        session.handle_event(
            wheel(layout.area.x, layout.area.y, PointerWheelDirection::Down),
            NOW
        ),
        Redraw::Needed
    );
    let prompt = session.prompt.as_ref().expect("the prompt stays open");
    assert_eq!(prompt.completion.as_ref().unwrap().selected_row(), selected);
    assert_eq!(prompt.line.text(), text);
    assert!(prompt.completion_viewport.first_line() > 0);

    press_code(&mut session, KeyCode::Tab);
    let prompt = session.prompt.as_ref().expect("the prompt stays open");
    let selected = prompt.completion.as_ref().unwrap().selected_row();
    let first = usize::try_from(prompt.completion_viewport.first_line()).unwrap();
    assert!(
        first <= selected
            && selected
                < first.saturating_add(usize::from(prompt.completion_viewport.height_rows())),
        "keyboard cycling reconciles the selection into the candidate viewport"
    );
}

#[test]
fn completion_overlay_intercepts_wheel_before_the_buffer() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    type_keys(&mut session, "gg");
    press(&mut session, ':');
    let candidates = (0..12)
        .map(|index| format!("candidate-{index:02}"))
        .collect();
    let completion =
        LineCompletion::open("", candidates, 64, crate::completion::CompletionCycle::Next)
            .expect("the fixture opens a completion");
    session.prompt.as_mut().unwrap().completion = Some(completion);
    session.reconcile_completion();
    let window = session.windows.focused_window();
    let before = first_line(&session, window);
    let layout = session
        .completion_layout()
        .expect("the completion is visible");

    let _ = session.handle_event(
        wheel(layout.area.x, layout.area.y, PointerWheelDirection::Down),
        NOW,
    );
    assert_eq!(first_line(&session, window), before);
}

#[test]
fn decorative_float_passes_wheel_through_to_the_buffer() {
    let mut session = with_text(&(0..40).map(|_| "line").collect::<Vec<_>>());
    type_keys(&mut session, "gg");
    session.float = Some(Float::text("note", "decorative overlay"));
    let window = session.windows.focused_window();
    let before = first_line(&session, window);

    assert_eq!(
        session.handle_event(wheel(10, 3, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    assert!(first_line(&session, window) > before);
    assert!(
        session.float.is_some(),
        "pointer input does not close decoration"
    );
}
///
/// No test reads the directory, because the session hands every read to the
/// bounded worker service.
fn workspace_root() -> PathBuf {
    std::env::current_dir().expect("the test process holds a working directory")
}

/// The which-key delay of the settings that every test session holds.
const WHICH_KEY_DELAY: Duration = WHICH_KEY_DELAY_DEFAULT;

/// Creates one sidebar session with a completed root listing.
fn sidebar_session(entries: &[&str]) -> Session {
    let mut session = session(80, 10);
    let root = workspace_root();
    let _ = session.apply_workspace_result(WorkspaceResult::Directory {
        path: root.clone(),
        outcome: Ok(DirectoryListing {
            path: root,
            identity: DirectoryIdentity::Root,
            entries: entries
                .iter()
                .map(|name| TreeEntry {
                    name: (*name).to_owned(),
                    kind: kvim_workspace::EntryKind::File,
                    link: LinkKind::Direct,
                })
                .collect(),
            truncation: Truncation::Complete,
        }),
    });
    press_ctrl(&mut session, 'e');
    press_ctrl(&mut session, 'h');
    session
}

#[test]
fn the_sidebar_scrollbar_column_scrolls_on_a_wheel_and_selects_on_no_press() {
    let names: Vec<String> = (0..32).map(|index| format!("file-{index:02}.rs")).collect();
    let entry_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut session = sidebar_session(&entry_refs);
    let area = session
        .tree_region
        .and_then(|id| session.windows.layout().area(id))
        .expect("the file sidebar is visible");
    // The body reserves its last column for the scrollbar.
    let column = area.right().saturating_sub(1);
    let row = area.y.saturating_add(TREE_TITLE_ROWS);
    let selected = session.tree.selected_entry_name();

    // A press on the track carries no entry, so it selects and focuses nothing.
    let focused = session.windows.focused_region();
    assert_eq!(
        session.handle_event(click(column, row), NOW),
        Redraw::Skipped
    );
    assert_eq!(session.tree.selected_entry_name(), selected);
    assert_eq!(session.windows.focused_region(), focused);

    // A wheel over the same column reaches the sidebar under it.
    let before = session.tree.view().first_line();
    assert_eq!(
        session.handle_event(wheel(column, row, PointerWheelDirection::Down), NOW),
        Redraw::Needed
    );
    assert!(session.tree.view().first_line() > before);
    assert_eq!(session.tree.selected_entry_name(), selected);
}

/// Returns a left click at the first visible file-sidebar entry.
fn sidebar_first_entry_click(session: &Session) -> TerminalEvent {
    let sidebar = session.tree_region.expect("the sidebar is visible");
    let area = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    click(area.x, area.y.saturating_add(TREE_TITLE_ROWS))
}

/// Creates a session over one terminal size.
fn session(width: u16, height: u16) -> Session {
    Session::new(
        Rect::new(0, 0, width, height),
        EditorSettings::default(),
        test_root(workspace_root()),
    )
}

/// Creates a session with host-owned command and status rows.
fn integrated_session(width: u16, height: u16) -> Session {
    Session::new_with_registry_and_presentation(
        Rect::new(0, 0, width, height),
        EditorSettings::default(),
        test_root(workspace_root()),
        kvim_input::Registry::first_release(),
        crate::embed::EditorPresentation::new(false, false, false, false),
    )
}

/// Feeds one plain character key and returns the redraw request.
pub(super) fn press(session: &mut Session, value: char) -> Redraw {
    show_question(session);
    session.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(value))), NOW)
}

/// Draws the frame that a new question waits for, as the event loop does
/// before it reads the next key.
pub(super) fn show_question(session: &Session) {
    if session.question_awaits_frame() {
        let _ = draw(session);
    }
}

/// Feeds one plain key without a character.
pub(super) fn press_code(session: &mut Session, code: KeyCode) -> Redraw {
    show_question(session);
    session.handle_event(TerminalEvent::Key(Key::plain(code)), NOW)
}

/// Feeds one character key with the control chord.
pub(super) fn press_ctrl(session: &mut Session, value: char) -> Redraw {
    show_question(session);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char(value))), NOW)
}

/// Feeds one key without a character with the control chord.
pub(super) fn press_ctrl_code(session: &mut Session, code: KeyCode) -> Redraw {
    session.handle_event(TerminalEvent::Key(Key::ctrl(code)), NOW)
}

/// Feeds a run of plain character keys.
pub(super) fn type_keys(session: &mut Session, keys: &str) {
    for value in keys.chars() {
        press(session, value);
    }
}

/// Answers the open yes/no dialog through its direct key.
pub(super) fn answer(session: &mut Session, text: &str) -> Redraw {
    let key = if text.eq_ignore_ascii_case("y") || text.eq_ignore_ascii_case("yes") {
        'y'
    } else {
        'n'
    };
    press(session, key)
}

/// Returns the open question, or an empty text while none waits.
pub(super) fn question(session: &Session) -> String {
    session
        .visible()
        .confirmation
        .map_or_else(String::new, |confirmation| {
            confirmation.question().to_owned()
        })
}

/// Returns the text of the open prompt, or an empty text while none is open.
fn prompt_text(session: &Session) -> String {
    session
        .visible()
        .prompt
        .map_or_else(String::new, |prompt| prompt.line.text().to_owned())
}

/// Returns the cursor of the open prompt, counted in characters.
fn prompt_cursor(session: &Session) -> usize {
    session
        .visible()
        .prompt
        .map_or(0, |prompt| prompt.line.cursor())
}

/// Places the cursor of the open prompt at one character position.
///
/// The helper places the position directly, exactly as the seed of a prompt
/// does, so a test of one edit needs no run of motion keys before it. A test of
/// a motion presses the motion key instead.
fn place_prompt_cursor(session: &mut Session, cursor: usize) {
    let prompt = session.prompt.as_mut().expect("the test opened a prompt");
    assert!(
        cursor <= prompt.line.text().chars().count(),
        "the test places the cursor inside the line"
    );
    prompt.line = EditedLine::opened_at(
        prompt.line.text().to_owned(),
        cursor,
        prompt.line.chars_max(),
    )
    .expect("the existing prompt text meets its existing limit");
}

/// Reports whether the open prompt holds a completion.
fn completing(session: &Session) -> bool {
    session
        .visible()
        .prompt
        .is_some_and(|prompt| prompt.completion.is_some())
}

/// Returns what the open completion of the prompt shows.
///
/// A prompt without a completion reports [`CompletionOutcome::Missed`], because
/// no candidate reached its line.
fn completion_outcome(session: &Session) -> CompletionOutcome {
    session
        .visible()
        .prompt
        .and_then(|prompt| prompt.completion.as_ref())
        .map_or(CompletionOutcome::Missed, LineCompletion::outcome)
}

/// Returns the message text, or an empty text while the line is empty.
pub(super) fn message(session: &Session) -> String {
    session
        .message()
        .map_or_else(String::new, |message| message.text().to_owned())
}

/// Creates a session that holds the given lines, with the cursor at the start.
fn with_text(lines: &[&str]) -> Session {
    let mut session = session(60, 20);
    press(&mut session, 'i');
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            press_code(&mut session, KeyCode::Enter);
        }
        type_keys(&mut session, line);
    }
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "gg");
    session
}

/// Returns the selection of the active Visual mode.
fn selection(session: &Session) -> Option<Selection> {
    session.selection()
}

fn character_selection(session: &Session) -> (usize, usize) {
    let Some(Selection::Characterwise(range)) = selection(session) else {
        panic!("the drag must create a characterwise selection");
    };
    (range.start().get(), range.end().get())
}

#[test]
fn the_mode_follows_the_mode_commands_and_returns_with_escape() {
    let mut session = session(40, 10);
    assert_eq!(session.mode(), Mode::Normal);
    for (keys, expected) in [
        ("i", Mode::Insert),
        ("v", Mode::Visual),
        ("V", Mode::VisualLine),
    ] {
        type_keys(&mut session, keys);
        assert_eq!(session.mode(), expected, "`{keys}` must reach {expected}");
        press_code(&mut session, KeyCode::Esc);
        assert_eq!(session.mode(), Mode::Normal);
    }
}

#[test]
fn insert_mode_typing_reaches_the_buffer_including_digits() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    // A digit is buffer text in Insert mode, never a command count.
    type_keys(&mut session, "let x = 42;");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "y");
    assert_eq!(session.buffer().to_string(), "let x = 42;\ny\n");
    assert!(session.buffer().is_modified());

    // The same digit opens a count again after the mode returns to Normal.
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "2gg");
    assert_eq!(session.buffer().to_string(), "let x = 42;\ny\n");
}

#[test]
fn insert_mode_wires_enter_and_backspace_to_the_editor_entry_points() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "    alpha");

    // `Enter` copies the indent of the previous non-empty line.
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    assert_eq!(session.buffer().to_string(), "    alpha\n    beta\n");

    // `Backspace` deletes one character at a time.
    for _ in 0..4 {
        press_code(&mut session, KeyCode::Backspace);
    }
    assert_eq!(session.buffer().to_string(), "    alpha\n    \n");

    // At column zero it joins the cursor line with the line above it.
    for _ in 0..5 {
        press_code(&mut session, KeyCode::Backspace);
    }
    assert_eq!(session.buffer().to_string(), "    alpha\n");
}

#[test]
fn insert_mode_wires_the_control_w_chord_to_the_word_delete() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha beta");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        session.buffer().to_string(),
        "alpha \n",
        "`Ctrl-W` reaches the word delete instead of no binding"
    );
}

#[test]
fn the_tab_key_follows_the_indent_settings() {
    let mut soft = session(40, 10);
    press(&mut soft, 'i');
    press_code(&mut soft, KeyCode::Tab);
    assert_eq!(soft.buffer().to_string(), "    \n");

    let mut settings = EditorSettings::default();
    settings.indent.expand_tab = false;
    let mut hard = Session::new(
        Rect::new(0, 0, 40, 10),
        settings,
        test_root(workspace_root()),
    );
    press(&mut hard, 'i');
    press_code(&mut hard, KeyCode::Tab);
    assert_eq!(hard.buffer().to_string(), "\t\n");
}

#[test]
fn a_window_command_changes_the_tree_and_the_last_close_ends_the_session() {
    let mut session = session(80, 20);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.run_state(), RunState::Running);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('q'))), NOW);
    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(session.run_state(), RunState::Running);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('q'))), NOW);
    assert_eq!(
        session.run_state(),
        RunState::Finished,
        "closing the last window ends the editor"
    );
}

#[test]
fn the_focused_file_tree_answers_the_resize_keys() {
    // The sidebar owns its own binding scope, so the resize keys must live in
    // that scope as well as in the Normal scope.
    let mut session = session(120, 20);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('e'))), NOW);
    let width = |session: &Session| {
        session
            .windows()
            .sidebar(SidebarSide::Right)
            .expect("`Ctrl-E` opens the file tree")
            .width_cells()
    };
    let opened = width(&session);

    assert_eq!(
        session.handle_event(TerminalEvent::Key(Key::ctrl_alt(KeyCode::Char('h'))), NOW),
        Redraw::Needed
    );
    assert_eq!(width(&session), opened + 6, "the inner border moves left");

    assert_eq!(
        session.handle_event(TerminalEvent::Key(Key::ctrl_alt(KeyCode::Char('l'))), NOW),
        Redraw::Needed
    );
    assert_eq!(width(&session), opened, "the inner border moves back");
}

#[test]
fn only_a_visible_change_requests_a_new_frame() {
    let mut session = session(40, 10);
    // A resize to the same size changes no rectangle.
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 40,
                rows: 10
            },
            NOW
        ),
        Redraw::Skipped
    );
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 30,
                rows: 8
            },
            NOW
        ),
        Redraw::Needed
    );
    // A pending sequence shows nothing until the which-key delay passes.
    assert_eq!(press(&mut session, 'g'), Redraw::Skipped);
    assert_eq!(press(&mut session, 'g'), Redraw::Needed);
}

#[test]
fn the_which_key_deadline_is_the_only_time_driven_change() {
    let mut session = session(60, 20);
    assert_eq!(session.next_deadline(), None, "no sequence is pending");

    press(&mut session, ' ');
    assert_eq!(
        session.next_deadline(),
        Some(WHICH_KEY_DELAY),
        "the loop wakes when the overlay appears"
    );
    assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Needed);
    assert_eq!(
        session.next_deadline(),
        None,
        "the overlay is visible, and the sequence itself never expires"
    );
    // The sequence survives every later tick, so the user keeps reading.
    assert_eq!(session.tick(Duration::from_secs(3_600)), Redraw::Skipped);
    press(&mut session, 'q');
    assert_eq!(
        session.run_state(),
        RunState::Finished,
        "the late key still completes `Space q`"
    );
}

/// Returns the key labels of the visible which-key rows.
fn which_key_labels(session: &Session) -> Vec<String> {
    session
        .visible()
        .which_key
        .map(|view| {
            view.rows
                .iter()
                .map(|row| row.key_label().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn backspace_steps_the_which_key_overlay_back_one_level() {
    let mut session = session(60, 20);
    press(&mut session, ' ');
    session.tick(WHICH_KEY_DELAY);
    let leader = which_key_labels(&session);
    assert!(leader.contains(&"w".to_owned()), "the leader hints `w`");

    press(&mut session, 'w');
    assert_eq!(
        which_key_labels(&session),
        vec!["a".to_owned(), "q".to_owned(), "w".to_owned()],
        "the write group hints its three commands"
    );

    // The first step back returns to the leader level, and the overlay stays
    // visible without a second which-key delay.
    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert_eq!(
        session.resolver.pending_keys(),
        [Key::plain(KeyCode::Char(' '))]
    );
    assert_eq!(which_key_labels(&session), leader);

    // The second step back removes the last key, so the overlay closes.
    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert!(session.resolver.pending_keys().is_empty());
    assert!(session.visible().which_key.is_none());
    assert!(
        !session.buffer().is_modified(),
        "a step back runs no command of the level behind it"
    );
}

#[test]
fn backspace_steps_back_only_while_a_which_key_sequence_is_pending() {
    // The step back routes on the pending sequence, not on the mode, so every
    // other owner of `Backspace` keeps the key.
    let mut session = session(60, 20);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    assert!(session.resolver.pending_keys().is_empty());

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(session.buffer().to_string(), "alph\n");
}

#[test]
fn escape_closes_the_which_key_overlay_and_runs_no_command() {
    let mut session = session(60, 20);
    press(&mut session, ' ');
    press(&mut session, 'w');
    session.tick(WHICH_KEY_DELAY);
    assert!(session.visible().which_key.is_some());

    press_code(&mut session, KeyCode::Esc);
    assert!(session.resolver.pending_keys().is_empty());
    assert!(session.visible().which_key.is_none());
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "the escape runs no command of the level behind it"
    );
    assert!(!session.buffer().is_modified());
}

#[test]
fn host_owned_which_key_has_no_internal_deadline_or_rows() {
    let mut session = session(60, 20).with_embedded_which_key(false);

    press(&mut session, ' ');
    assert_eq!(session.next_deadline(), None);
    assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Skipped);
    assert!(session.visible().which_key.is_none());
    press(&mut session, 'q');
    assert_eq!(session.run_state(), RunState::Finished);
}

/// Feeds one bounded bracketed-paste block.
fn paste(session: &mut Session, text: &str) -> Redraw {
    let block = PasteText::new(text).expect("the block is bounded");
    session.handle_event(TerminalEvent::Paste(block), NOW)
}

#[test]
fn one_paste_block_inserts_as_one_undo_unit() {
    // The terminal reports one bracketed paste as one event, so the editor
    // applies it as one edit transaction. A run of key presses would need one
    // undo for every character. See `docs/input-actions.md`.
    let mut session = with_text(&["alpha"]);
    press(&mut session, 'i');

    assert_eq!(paste(&mut session, "one two"), Redraw::Needed);
    assert_eq!(session.buffer().to_string(), "one twoalpha\n");

    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "u");
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_paste_block_outside_insert_mode_changes_no_text() {
    // Normal mode owns no text fallback, so a paste block reaches no buffer.
    let mut session = with_text(&["alpha"]);

    assert_eq!(paste(&mut session, "one two"), Redraw::Skipped);
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_paste_block_reaches_the_open_prompt_line() {
    let mut session = session(60, 20);
    press(&mut session, ':');

    let _ = paste(&mut session, "write");

    assert_eq!(prompt_text(&session), "write");
}

#[test]
fn unsupported_input_resets_every_pending_grammar_phase() {
    // A rejected chord must never run the binding of its unmodified key, so
    // the pending count and the pending operator both end here.
    let mut session = with_text(&["alpha beta", "gamma delta", "epsilon zeta"]);
    type_keys(&mut session, "2d");

    let _ = session.handle_event(TerminalEvent::Unsupported, NOW);

    // The operator is gone, so `d` opens a new one and `d` completes it. One
    // line leaves the buffer, not the two that the abandoned count named.
    type_keys(&mut session, "dd");
    assert_eq!(session.buffer().to_string(), "gamma delta\nepsilon zeta\n");
}

#[test]
fn unsupported_input_changes_no_text_and_no_mode() {
    let mut session = with_text(&["alpha"]);
    press(&mut session, 'i');

    assert_eq!(
        session.handle_event(TerminalEvent::Unsupported, NOW),
        Redraw::Skipped
    );
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_cancel_key_hides_the_overlay_and_keeps_the_mode() {
    for cancel in [
        TerminalEvent::Key(Key::plain(KeyCode::Esc)),
        TerminalEvent::Key(Key::ctrl(KeyCode::Char('c'))),
    ] {
        let mut session = session(60, 20);
        press(&mut session, 'v');
        type_keys(&mut session, " ");
        assert_eq!(session.tick(WHICH_KEY_DELAY), Redraw::Needed);
        assert_eq!(session.next_deadline(), None);

        assert_eq!(session.handle_event(cancel.clone(), NOW), Redraw::Needed);
        assert_eq!(
            session.mode(),
            Mode::Visual,
            "a cancel of pending input keeps the mode"
        );
        // A second cancel leaves the mode, because no input is pending.
        session.handle_event(cancel, NOW);
        assert_eq!(session.mode(), Mode::Normal);
    }
}

#[test]
fn the_visual_modes_switch_between_each_other_and_keep_the_anchor() {
    let control_v = TerminalEvent::Key(Key::ctrl(KeyCode::Char('v')));
    let cases: [(&str, Mode); 9] = [
        ("v", Mode::Visual),
        ("vV", Mode::VisualLine),
        ("vv", Mode::Normal),
        ("vVv", Mode::Visual),
        ("vVV", Mode::Normal),
        ("V", Mode::VisualLine),
        ("Vv", Mode::Visual),
        ("VV", Mode::Normal),
        ("vVvV", Mode::VisualLine),
    ];
    for (keys, expected) in cases {
        let mut session = with_text(&["alpha beta", "gamma delta"]);
        type_keys(&mut session, "jll");
        type_keys(&mut session, keys);
        assert_eq!(session.mode(), expected, "`{keys}` must reach {expected}");
    }

    // `Ctrl-V` completes the matrix and repeats into Normal mode.
    let mut session = with_text(&["alpha beta", "gamma delta"]);
    type_keys(&mut session, "v");
    session.handle_event(control_v.clone(), NOW);
    assert_eq!(session.mode(), Mode::VisualBlock);
    type_keys(&mut session, "V");
    assert_eq!(session.mode(), Mode::VisualLine);
    session.handle_event(control_v.clone(), NOW);
    assert_eq!(session.mode(), Mode::VisualBlock);
    session.handle_event(control_v, NOW);
    assert_eq!(session.mode(), Mode::Normal);

    // The anchor survives the switch: the selection still starts where `v` did.
    let mut session = with_text(&["alpha beta", "gamma delta"]);
    type_keys(&mut session, "vlll");
    let before = selection(&session).expect("a Visual mode always holds a selection");
    type_keys(&mut session, "V");
    let after = selection(&session).expect("a Visual mode always holds a selection");
    assert_ne!(
        std::mem::discriminant(&before),
        std::mem::discriminant(&after),
        "only the shape of the selection changes"
    );
    type_keys(&mut session, "v");
    assert_eq!(
        selection(&session),
        Some(before),
        "the anchor and the cursor return the original selection"
    );
}

#[test]
fn the_command_line_runs_the_fixed_command_set_and_rejects_the_rest() {
    let mut session = session(60, 12);
    press(&mut session, 'i');
    type_keys(&mut session, "one");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "two");
    press_code(&mut session, KeyCode::Esc);

    // `:<number>` moves the cursor to that line.
    press(&mut session, ':');
    type_keys(&mut session, "1");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.mode(), Mode::Normal);
    assert_eq!(message(&session), "");

    // Every unknown line is a typed rejection.
    press(&mut session, ':');
    type_keys(&mut session, "wqall");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );

    // A scratch buffer holds no file name, so `:w` needs one first.
    press(&mut session, ':');
    type_keys(&mut session, "w");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        message(&session),
        "the buffer holds no file name; use :w <path> to name one"
    );

    // A buffer without a file name refuses the reload and asks nothing,
    // because no file can replace its text.
    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        message(&session),
        "the buffer holds no file name; use :w <path> to name one"
    );
    assert_eq!(question(&session), "", "a refusal asks nothing");

    // `:q` refuses to lose the unsaved changes.
    run_command(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(message(&session), SCRATCH_REFUSAL);

    // `:q!` discards them and ends the editor.
    press(&mut session, ':');
    type_keys(&mut session, "q!");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.run_state(), RunState::Finished);
}

/// Reports two messages and returns both texts, oldest first.
///
/// The second message replaces the first one on the message line, so the
/// message line alone loses the first text.
fn report_two_messages(session: &mut Session) -> (String, String) {
    // A scratch buffer holds no file name, so `:w` refuses the save.
    press(session, ':');
    type_keys(session, "w");
    press_code(session, KeyCode::Enter);
    let replaced = message(session);
    assert!(!replaced.is_empty(), "the refused save reports its reason");

    press(session, ':');
    type_keys(session, "wqall");
    press_code(session, KeyCode::Enter);
    let newest = message(session);
    assert_ne!(
        newest, replaced,
        "the message line keeps the newest message only"
    );
    (replaced, newest)
}

/// Opens the editor log and returns the rows of the new buffer.
fn open_log(session: &mut Session, name: &str) -> Vec<String> {
    press(session, ':');
    type_keys(session, name);
    press_code(session, KeyCode::Enter);
    assert_eq!(session.active_buffer().name(), "[Logs]");
    session
        .buffer()
        .to_string()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_log_command_opens_a_snapshot_that_holds_a_replaced_message() {
    let mut session = session(60, 12);
    let (replaced, newest) = report_two_messages(&mut session);

    // `:l` is the declared abbreviation of `:logs`.
    let rows = open_log(&mut session, "l");
    assert_eq!(rows.len(), 2, "the log holds both messages, not {rows:?}");
    assert!(
        rows[0].ends_with(&replaced),
        "the replaced message survives in {:?}",
        rows[0]
    );
    assert!(
        rows[1].ends_with(&newest),
        "the newest message is the last row, not {:?}",
        rows[1]
    );
    assert!(
        rows[0].contains("ERROR MESSAGE"),
        "one entry names its severity and its source in {:?}",
        rows[0]
    );

    // The buffer is an ordinary scratch buffer over generated text.
    assert_eq!(session.active_buffer().path(), None);
    assert!(
        !session.active_buffer().is_modified(),
        "the new buffer holds no unsaved change"
    );
    // The command line clears the message line when it opens, exactly as it
    // does for every other command, and the log command reports nothing.
    assert_eq!(message(&session), "");
}

#[test]
fn the_diagnostics_command_probes_off_the_event_loop_and_opens_the_report() {
    let mut session = session(60, 12);
    // The declared minimum of the name reaches the command, so `:d` runs it.
    run_command(&mut session, "d");

    // The probe reads the executable search path, so the command opens no
    // buffer yet and the message line names the wait.
    assert_eq!(session.active_buffer().name(), "[Scratch]");
    assert_eq!(
        message(&session),
        "the host report is running; its buffer opens when it answers"
    );

    // The event loop hands the request to the bounded worker service, and one
    // command produces exactly one request.
    let request = session
        .take_host_request()
        .expect("the command asked for one probe");
    assert!(
        session.take_host_request().is_none(),
        "one command asks for one probe"
    );

    let report = request.run();
    assert_eq!(session.apply_host_report(&report), Redraw::Needed);
    assert_eq!(session.active_buffer().name(), "[Diagnostics]");
    let text = session.buffer().to_string();
    assert!(text.contains("Language servers ("), "{text}");
    assert!(text.contains("Formatters ("), "{text}");
    assert!(text.contains("rust-analyzer"), "{text}");

    // The probe answered, so the note that named the wait leaves the message
    // line with the buffer that it promised.
    assert_eq!(message(&session), "");

    // The buffer is an ordinary scratch buffer over generated text.
    assert_eq!(session.active_buffer().path(), None);
    assert!(!session.active_buffer().is_modified());
}

#[test]
fn a_second_diagnostics_command_starts_no_second_probe() {
    let mut session = session(60, 12);
    run_command(&mut session, "diagnostics");
    let request = session
        .take_host_request()
        .expect("the first command asked for one probe");

    // The probe already runs, so the second command reports the same state and
    // queues nothing.
    run_command(&mut session, "diagnostics");
    assert!(
        session.take_host_request().is_none(),
        "the running probe answers both commands"
    );

    let report = request.run();
    assert_eq!(session.apply_host_report(&report), Redraw::Needed);
    assert_eq!(
        session.buffers().len(),
        2,
        "the two commands open one buffer"
    );

    // The finished probe leaves the session ready for a fresh report.
    run_command(&mut session, "diagnostics");
    assert!(
        session.take_host_request().is_some(),
        "a later command asks for a fresh probe"
    );
}

#[test]
fn a_failed_host_probe_opens_no_buffer_and_reports_the_outcome() {
    let mut session = session(60, 12);
    run_command(&mut session, "diagnostics");
    let _request = session
        .take_host_request()
        .expect("the command asked for one probe");

    assert_eq!(
        session.abandon_host_request(HostProbeFailure::Timeout),
        Redraw::Needed
    );
    assert_eq!(message(&session), "the host report passed its deadline");
    assert_eq!(session.buffers().len(), 1, "the failure opens no buffer");

    // The abandoned probe leaves the session ready for a fresh report.
    run_command(&mut session, "diagnostics");
    assert!(session.take_host_request().is_some());
}

#[test]
fn an_edit_of_the_log_buffer_changes_no_entry_and_a_second_log_builds_a_new_snapshot() {
    let mut session = session(60, 12);
    let (_, newest) = report_two_messages(&mut session);
    let rows = open_log(&mut session, "logs");
    let edited = session.buffers().ids();

    // The user edits the snapshot like any other buffer.
    press(&mut session, 'i');
    type_keys(&mut session, "note");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());

    // The edit changed no entry, so the next snapshot holds the same rows.
    assert_eq!(open_log(&mut session, "logs"), rows);

    // The same report reaches the log again. The log collapses a repeated
    // report, so the next snapshot counts it instead of adding one row.
    press(&mut session, ':');
    type_keys(&mut session, "wqall");
    press_code(&mut session, KeyCode::Enter);
    let grown = open_log(&mut session, "logs");
    assert_eq!(grown.len(), 2, "a repeated report adds no row to {grown:?}");
    assert!(
        grown[1].ends_with(&format!("{newest} (x2)")),
        "the repeat raises the count of the newest entry, not {:?}",
        grown[1]
    );
    assert_ne!(grown, rows, "the command builds the snapshot again");

    // Every earlier snapshot stayed as it was.
    let first = edited
        .last()
        .and_then(|id| session.buffers().get(*id))
        .expect("the first log buffer is still loaded");
    assert!(
        first.text().to_string().starts_with("note"),
        "the first log buffer keeps the edit of the user"
    );
}

#[test]
fn the_command_line_completes_a_command_name_and_wraps_the_cycle() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "q");
    assert!(!completing(&session), "the typed text opens no completion");

    // The completion offers the full names. The text holds no `!`, so the
    // offer holds `qa` and `quit`.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "qa");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // An empty line names every command, so the first cycle writes the first
    // candidate and opens the list.
    press(&mut session, ':');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "diagnostics");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    for expected in [
        "edit", "logs", "qa", "quit", "recover", "wa", "wq", "wqa", "write", "x", "xa",
    ] {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), expected);
    }

    // The candidates stay anchored to the typed text, so the cycle wraps
    // instead of narrowing the list to the written candidate.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "diagnostics");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
}

#[test]
fn no_completion_cycle_writes_a_force_variant_that_the_user_did_not_type() {
    let mut session = modified_session();
    press(&mut session, ':');
    type_keys(&mut session, "qu");

    // `quit!` discards the unsaved changes and asks nothing, so no cycle of a
    // text without a `!` writes it.
    for _ in 0..4 {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), "quit");
    }

    // The completed line runs `:quit`, which refuses to discard.
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(message(&session), SCRATCH_REFUSAL);
}

#[test]
fn the_command_line_completion_answers_the_size_of_its_candidate_set() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "w");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "wa");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    for expected in ["wq", "wqa", "write"] {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), expected);
    }
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        prompt_text(&session),
        "wa",
        "the list holds the four names that start with `w` alone"
    );
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // One candidate completes the line and opens no list.
    press(&mut session, ':');
    type_keys(&mut session, "wqa");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "wqa");
    assert_eq!(
        completion_outcome(&session),
        CompletionOutcome::Completed,
        "one candidate needs no list"
    );
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // A text that names no command changes nothing and reports nothing.
    press(&mut session, ':');
    type_keys(&mut session, "z");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "z");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");

    // A line number is no name, so the digits offer no candidate.
    press_code(&mut session, KeyCode::Backspace);
    type_keys(&mut session, "42");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "42");
    assert!(!completing(&session));
}

#[test]
fn the_command_line_completion_cycles_backward_and_restores_the_typed_text() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "w");

    // A backward cycle from the typed text wraps to the last candidate.
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "write");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "wqa");
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "wq");

    // The first cancel restores the typed text and closes the list.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "w");
    assert!(!completing(&session));
    assert!(
        session.visible().prompt.is_some(),
        "the first cancel keeps the command line open"
    );

    // The second cancel closes the command line.
    press_code(&mut session, KeyCode::Esc);
    assert!(session.visible().prompt.is_none());
    assert_eq!(session.mode(), Mode::Normal);
}

#[test]
fn one_typed_key_after_a_cycle_closes_the_list_and_reads_the_new_line() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    // An empty line names every command, so the second cycle reaches `edit`
    // and the list stays open.
    press_code(&mut session, KeyCode::Tab);
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);

    // The typed key continues from the line as it is shown.
    press(&mut session, '!');
    assert_eq!(prompt_text(&session), "edit!");
    assert!(
        !completing(&session),
        "one insert closes the candidate list"
    );

    // The next completion reads the new line and offers `edit!` alone, so it
    // never reuses the candidates of the closed list.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit!");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Completed);

    // One delete closes the list too, and the completion answers `edit` again.
    press_code(&mut session, KeyCode::Backspace);
    assert!(!completing(&session));
    assert_eq!(prompt_text(&session), "edit");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        prompt_text(&session),
        "edit",
        "the new line holds no `!`, so it offers `edit` alone"
    );
    assert_eq!(completion_outcome(&session), CompletionOutcome::Completed);
}

#[test]
fn enter_runs_the_command_that_the_completion_wrote_into_the_line() {
    let mut session = modified_session();
    press(&mut session, ':');
    type_keys(&mut session, "qu!");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "quit!");

    // The line shows `quit!`, so `Enter` discards the changes and asks nothing.
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(question(&session), "");
    assert_eq!(session.run_state(), RunState::Finished);
}

/// The workspace files that one test walk collects, in walk order.
///
/// The walk returns absolute paths below the workspace root, so the candidates
/// hold the same shape that the file picker receives.
fn walked_files() -> Vec<Candidate> {
    let root = test_root(workspace_root());
    [
        "src/session.rs",
        "src/main.rs",
        "docs/windows.md",
        "src/mode.rs",
    ]
    .into_iter()
    .map(|relative| {
        Candidate::file(
            &root,
            WorktreeRelativePath::new(relative).expect("the fixture path is valid"),
        )
    })
    .collect()
}

/// Answers the workspace walk that the open command line asked for.
///
/// The session performs no filesystem work, so the test plays the part of the
/// bounded worker service and hands the collected files back.
fn answer_completion_walk(session: &mut Session, files: Vec<Candidate>) {
    let request = session
        .take_completion_request()
        .expect("the open command line asks for one walk");
    assert!(
        matches!(&request, PickerRequest::Files { root } if root.as_path() == workspace_root()),
        "the walk starts at the workspace root, so no candidate leaves it"
    );
    apply_completion_walk(session, files);
}

/// Hands the collected files of one taken walk back to the session.
fn apply_completion_walk(session: &mut Session, files: Vec<Candidate>) {
    assert_eq!(
        session.apply_completion_result(PickerResult::Candidates {
            query: String::new(),
            candidates: files,
            truncated: false,
        }),
        Redraw::Skipped,
        "the list opens on the next completion key, so the frame is unchanged"
    );
}

#[test]
fn the_command_line_completes_a_path_with_the_ranking_of_the_picker() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/m");
    answer_completion_walk(&mut session, walked_files());

    // The query reaches the directory of a file, so the completion matches the
    // complete path as the picker does. The two names hold the same score and
    // the same width, so the source order decides between them.
    assert_eq!(
        crate::completion::command_line_candidates("e src/m", &walked_files(), None),
        ["e src/main.rs", "e src/mode.rs"],
        "the completion applies the shared fuzzy ranking"
    );

    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/mode.rs");

    // The completed line keeps the command name that the user typed, and the
    // parser accepts it.
    assert_eq!(
        CommandLineCommand::parse(&prompt_text(&session)),
        Ok(CommandLineCommand::Edit(PathBuf::from("src/mode.rs")))
    );

    // The candidates stay anchored to the typed text, so the cycle wraps.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "e src/m");
}

#[test]
fn a_completion_places_the_cursor_after_the_written_candidate() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/m");
    answer_completion_walk(&mut session, walked_files());

    // The candidate replaces the whole line, so the reader continues after it.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(prompt_cursor(&session), 13);

    // The cancelled completion restores the typed text, and the cursor follows
    // that text to its end.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "e src/m");
    assert_eq!(prompt_cursor(&session), 7);
}

#[test]
fn the_command_line_offers_no_path_before_the_walk_answers() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");

    // The walk still waits for the worker service, so the key changes nothing
    // and reports nothing. The event loop never waits for the result.
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src/ma");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");

    // The same key offers the files after the result arrives.
    answer_completion_walk(&mut session, walked_files());
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e src/main.rs");
}

#[test]
fn a_path_without_a_match_and_an_empty_walk_open_no_list() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e zz");
    answer_completion_walk(&mut session, walked_files());
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e zz");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");
    press_code(&mut session, KeyCode::Esc);

    // A walk that collected no file leaves the command line in the same state.
    press(&mut session, ':');
    type_keys(&mut session, "e src");
    answer_completion_walk(&mut session, Vec::new());
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");
}

#[test]
fn only_the_path_argument_of_edit_reads_the_workspace_files() {
    let mut session = session(60, 12);
    press(&mut session, ':');

    // A line without a blank still names a command, so the name source answers
    // and no walk of the workspace starts.
    type_keys(&mut session, "e");
    assert!(session.take_completion_request().is_none());
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit");
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // `:e!` reloads the buffer, and `:q` closes it, so neither takes a path.
    for line in ["e! src", "q src"] {
        press(&mut session, ':');
        type_keys(&mut session, line);
        assert!(
            session.take_completion_request().is_none(),
            "`:{line}` takes no path, so it asks for no walk"
        );
        assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
        assert_eq!(prompt_text(&session), line);
        assert!(!completing(&session));
        press_code(&mut session, KeyCode::Esc);
    }
}

/// Types one command line and counts the walks that it asked for.
///
/// The test plays the part of the event loop and takes the request after every
/// key, exactly as `submit_completion_work` does.
fn walks_asked(session: &mut Session, line: &str) -> usize {
    let mut asked = 0;
    for value in line.chars() {
        press(session, value);
        if session.take_completion_request().is_some() {
            asked += 1;
        }
    }
    asked
}

#[test]
fn only_a_line_that_holds_a_path_argument_asks_for_the_workspace_walk() {
    // Most command lines take no path, so they walk no directory at all.
    for line in [
        "w", "q", "wq", "q!", "42", "e", "e!", "q src", "e! src", "x foo",
    ] {
        let mut session = session(60, 12);
        press(&mut session, ':');
        assert_eq!(
            walks_asked(&mut session, line),
            0,
            "`:{line}` holds no path argument, so it asks for no walk"
        );
    }

    // The line asks once, when it first holds a path argument. Every later
    // character of that line asks for no second walk.
    for line in ["e ", "e src/ma", "edit src/main.rs", "e  x"] {
        let mut session = session(60, 12);
        press(&mut session, ':');
        assert_eq!(
            walks_asked(&mut session, line),
            1,
            "`:{line}` holds a path argument, so it asks for exactly one walk"
        );
    }
}

#[test]
fn one_open_command_line_asks_for_one_walk_and_the_next_line_asks_again() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert!(
        session.take_completion_request().is_some(),
        "the path argument asks for one walk"
    );
    // The event loop already took the request, so the rest of the line asks for
    // nothing more.
    type_keys(&mut session, "in");
    assert!(session.take_completion_request().is_none());

    // The walk that the line asked for still answers it.
    apply_completion_walk(&mut session, walked_files());
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");

    // The closed line drops its files, so the next line asks for its own walk.
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert!(session.take_completion_request().is_some());
}

#[test]
fn a_walk_that_answers_a_closed_command_line_fills_no_list() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e ");
    assert!(
        session.take_completion_request().is_some(),
        "the path argument of the open command line asks for one walk"
    );
    press_code(&mut session, KeyCode::Esc);

    // The line that asked for the walk is gone, so its result fills no cache.
    assert_eq!(
        session.apply_completion_result(PickerResult::Candidates {
            query: String::new(),
            candidates: walked_files(),
            truncated: false,
        }),
        Redraw::Skipped
    );

    // The next command line asks for its own walk and offers no path until it
    // answers.
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert!(session.take_completion_request().is_some());
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src/ma");
}

/// The refusal of `:q` over the modified scratch buffer.
const SCRATCH_REFUSAL: &str =
    "[Scratch] holds unsaved changes; save it with :w <path> or discard it with :q!";

/// Returns a session whose scratch buffer holds unsaved changes.
fn modified_session() -> Session {
    let mut session = session(60, 12);
    press(&mut session, 'i');
    type_keys(&mut session, "one");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.buffer().is_modified());
    session
}

/// Runs one command line and returns nothing, like a typed command.
pub(super) fn run_command(session: &mut Session, line: &str) {
    press(session, ':');
    type_keys(session, line);
    press_code(session, KeyCode::Enter);
}

#[test]
fn the_forced_quit_command_asks_nothing_and_ends_the_editor() {
    let mut session = modified_session();

    run_command(&mut session, "q!");

    assert_eq!(question(&session), "", "`:q!` asks nothing");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_quit_of_a_buffer_without_unsaved_changes_asks_nothing() {
    let mut session = session(60, 12);
    assert!(!session.buffer().is_modified());

    run_command(&mut session, "q");

    assert_eq!(
        question(&session),
        "",
        "a quit that destroys nothing asks nothing"
    );
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_cancelled_prompt_runs_no_command_and_gives_input_back_to_the_registry() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    // The prompt owns input, so `q` becomes prompt text instead of a command.
    type_keys(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "a cancelled command line never runs its line"
    );
    assert_eq!(session.mode(), Mode::Normal);
    press(&mut session, 'i');
    assert_eq!(
        session.mode(),
        Mode::Insert,
        "the registry owns input again"
    );
}

#[test]
fn a_backspace_on_the_empty_prompt_closes_it() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "q");
    press_code(&mut session, KeyCode::Backspace);
    press_code(&mut session, KeyCode::Backspace);
    // The prompt is closed, so the next key reaches the registry again.
    press(&mut session, 'i');
    assert_eq!(session.mode(), Mode::Insert);
}

#[test]
fn backspace_keeps_an_empty_rename_prompt_open_for_a_replacement_name() {
    let mut session = session(40, 10);
    session.open_prompt(PromptKind::Tree(TreePrompt::Rename));

    assert_eq!(prompt_text(&session), "");
    assert_eq!(
        press_code(&mut session, KeyCode::Backspace),
        Redraw::Skipped
    );
    assert!(
        session.visible().prompt.is_some(),
        "rename remains open after backspace reaches the empty line"
    );

    type_keys(&mut session, "replacement.txt");
    assert_eq!(prompt_text(&session), "replacement.txt");
    press_code(&mut session, KeyCode::Esc);
    assert!(
        session.visible().prompt.is_none(),
        "Escape still cancels rename"
    );
}

#[test]
fn the_control_w_chord_removes_one_word_from_the_prompt_line() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e ", "the chord removes one word");

    // The blanks between the cursor and the word go with the word, as they do
    // in Vim, in readline, and in every terminal shell.
    type_keys(&mut session, "write   ");
    assert_eq!(prompt_text(&session), "e write   ");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e ",
        "the trailing blanks go with the word"
    );
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "");

    // Unlike `Backspace`, the chord never closes the prompt, because a host can
    // bind `Ctrl-W` as its own prefix.
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Skipped);
    assert!(
        session.visible().prompt.is_some(),
        "the empty line keeps the prompt open"
    );
    assert_eq!(prompt_text(&session), "");
    // The prompt still owns input, so the next key writes text instead of
    // reaching the registry.
    press(&mut session, 'i');
    assert_eq!(session.mode(), Mode::Normal);
    assert_eq!(prompt_text(&session), "i");
}

#[test]
fn every_prompt_edit_moves_the_cursor_with_the_text() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    assert_eq!(
        prompt_cursor(&session),
        0,
        "an empty prompt opens with the cursor at the start"
    );

    type_keys(&mut session, "e write");
    assert_eq!(
        prompt_cursor(&session),
        7,
        "each insert steps the cursor over its own character"
    );

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(prompt_text(&session), "e writ");
    assert_eq!(prompt_cursor(&session), 6);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e ");
    assert_eq!(prompt_cursor(&session), 2);
}

#[test]
fn an_insert_writes_before_the_cursor_and_keeps_the_rest_of_the_line() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e main.rs");
    place_prompt_cursor(&mut session, 2);

    type_keys(&mut session, "src/");
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(
        prompt_cursor(&session),
        6,
        "the cursor stays after the written characters"
    );
}

#[test]
fn a_backspace_at_the_start_of_a_written_line_removes_nothing() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "quit");
    place_prompt_cursor(&mut session, 0);

    assert_eq!(
        press_code(&mut session, KeyCode::Backspace),
        Redraw::Skipped,
        "no character stands before the start of the line"
    );
    assert_eq!(prompt_text(&session), "quit");
    assert_eq!(prompt_cursor(&session), 0);
    assert!(
        session.visible().prompt.is_some(),
        "only the empty line closes the prompt"
    );
}

#[test]
fn a_word_delete_removes_the_word_before_the_cursor_alone() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    place_prompt_cursor(&mut session, 6);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e main.rs",
        "the text after the cursor stays"
    );
    assert_eq!(prompt_cursor(&session), 2);
}

#[test]
fn a_reader_corrects_the_start_of_a_long_line_and_keeps_the_end_of_it() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e srcc/main.rs");

    // `Home` reaches the start of the line, and the arrow keys walk to the
    // typing mistake without touching the name at the end.
    press_code(&mut session, KeyCode::Home);
    assert_eq!(prompt_cursor(&session), 0);
    for _ in 0..6 {
        press_code(&mut session, KeyCode::Right);
    }
    assert_eq!(prompt_cursor(&session), 6);

    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e src/main.rs",
        "the correction removed one character and kept the rest of the line"
    );
    assert_eq!(prompt_cursor(&session), 5);

    press_code(&mut session, KeyCode::End);
    assert_eq!(
        prompt_cursor(&session),
        13,
        "`End` returns to the end of the corrected line"
    );
}

#[test]
fn every_prompt_motion_stops_at_the_end_that_it_names() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    assert_eq!(prompt_cursor(&session), 13);

    // The line already ends where the cursor stands, so no forward motion
    // changes anything and none of them wraps to the start.
    assert_eq!(press_code(&mut session, KeyCode::Right), Redraw::Skipped);
    assert_eq!(press_code(&mut session, KeyCode::End), Redraw::Skipped);
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Skipped
    );
    assert_eq!(prompt_cursor(&session), 13);

    // The word motion lands where the word delete cuts, so both keys name the
    // same two words.
    assert_eq!(press_ctrl_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(press_ctrl_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 0);

    // The start of the line stops every backward motion in the same way.
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Left),
        Redraw::Skipped
    );
    assert_eq!(press_code(&mut session, KeyCode::Left), Redraw::Skipped);
    assert_eq!(press_code(&mut session, KeyCode::Home), Redraw::Skipped);
    assert_eq!(prompt_cursor(&session), 0);
    assert_eq!(
        prompt_text(&session),
        "e src/main.rs",
        "no motion changes the text of the line"
    );

    // The forward word motion returns over the same two words.
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Needed
    );
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Needed
    );
    assert_eq!(prompt_cursor(&session), 13);

    // One character forward and one character back reach the same neighbours.
    assert_eq!(press_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 12);
    assert_eq!(press_code(&mut session, KeyCode::Right), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 13);
}

#[test]
fn a_word_delete_after_a_motion_removes_the_word_before_the_moved_position() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");

    press_ctrl_code(&mut session, KeyCode::Left);
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "src/main.rs",
        "the delete removed the command word and kept the path after the cursor"
    );
    assert_eq!(prompt_cursor(&session), 0);
}

#[test]
fn the_prompt_cursor_counts_characters_and_not_bytes() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "eä語");
    assert_eq!(
        prompt_cursor(&session),
        3,
        "three characters stand before the cursor, and six bytes"
    );

    place_prompt_cursor(&mut session, 1);
    type_keys(&mut session, "ß");
    assert_eq!(prompt_text(&session), "eßä語");
    assert_eq!(prompt_cursor(&session), 2);

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(prompt_text(&session), "eä語");
    assert_eq!(prompt_cursor(&session), 1);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "ä語",
        "the word delete stops at the cursor as well"
    );
    assert_eq!(prompt_cursor(&session), 0);
}

#[test]
fn the_rename_seed_does_not_panic_for_a_name_with_no_stem() {
    // A submitted rename to `.` or `..` is later refused, but the seed
    // builds before any check runs, so it must still open without a panic.
    // The filesystem refuses to hold an entry literally named `.` or `..`,
    // so this test calls the constructor directly instead of driving it
    // through a real rename key over a real entry.
    for name in [".", ".."] {
        let seed = PromptSeed::before_extension(name.to_owned());
        assert_eq!(
            seed.cursor,
            name.chars().count(),
            "a name with no stem places the cursor at its end"
        );
    }
}

#[test]
fn every_prompt_but_rename_still_opens_with_the_cursor_after_its_text() {
    // `Session::prompt_seed` answers every other prompt kind with the same
    // catch-all arm, so one representative of it, driven through the command
    // line and the search prompt, stands for the rest; each specific prompt
    // kind keeps its own dedicated coverage elsewhere.
    let mut session = session(60, 10);
    press(&mut session, ':');
    assert_eq!(prompt_cursor(&session), 0, "the command line opens empty");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, '/');
    assert_eq!(prompt_cursor(&session), 0, "the search prompt opens empty");
}

/// The message that the test action of a confirmation reports.
const CONFIRMED: &str = "the confirmation reached its action";

/// Returns the focused stable answer of the open dialog.
fn focused_answer(session: &Session) -> Option<YesNo> {
    session
        .visible()
        .confirmation
        .map(OpenQuestion::focused_answer)
}

#[test]
fn confirmation_starts_on_safe_no_and_direct_keys_answer() {
    for (key, expected) in [('y', CONFIRMED), ('Y', CONFIRMED), ('n', ""), ('N', "")] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        assert_eq!(focused_answer(&session), Some(YesNo::No));
        assert_eq!(press(&mut session, key), Redraw::Needed);
        assert_eq!(message(&session), expected);
        assert_eq!(question(&session), "");
    }
}

#[test]
fn confirmation_pointer_uses_the_retained_non_zero_placement() {
    let mut session = Session::new(
        Rect::new(7, 3, 40, 10),
        EditorSettings::default(),
        test_root(workspace_root()),
    );
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(session.handle_event(motion(20, 8), NOW), Redraw::Skipped);
    assert_eq!(focused_answer(&session), Some(YesNo::No));

    let mut target = CellBuffer::empty(Rect::new(0, 0, 47, 13));
    session
        .confirmation
        .as_ref()
        .expect("the confirmation is open")
        .confirmation()
        .face
        .render(
            &mut target,
            Rect::new(7, 3, 40, 9),
            Rect::new(7, 3, 40, 9),
            kvim_ui::DialogStyles::default(),
            Style::default(),
        );
    let placement = session
        .confirmation
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("a successful frame publishes its exact placement");

    assert_eq!(placement.body_area.x, 7);
    assert_eq!(placement.body_area.y, 3);
    let yes = placement
        .choices
        .iter()
        .find(|choice| choice.identity == YesNo::Yes)
        .expect("the published placement names Yes")
        .area;
    let no = placement
        .choices
        .iter()
        .find(|choice| choice.identity == YesNo::No)
        .expect("the published placement names No")
        .area;

    assert_eq!(
        session.handle_event(motion(yes.x, yes.y), NOW),
        Redraw::Needed
    );
    assert_eq!(focused_answer(&session), Some(YesNo::Yes));
    assert_eq!(session.handle_event(click(no.x, no.y), NOW), Redraw::Needed);
    assert_eq!(
        question(&session),
        "",
        "a primary click on No closes safely"
    );

    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    session
        .confirmation
        .as_ref()
        .expect("the second confirmation is open")
        .confirmation()
        .face
        .render(
            &mut target,
            Rect::new(7, 3, 40, 9),
            Rect::new(7, 3, 40, 9),
            kvim_ui::DialogStyles::default(),
            Style::default(),
        );
    let yes = session
        .confirmation
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the second frame publishes a placement")
        .choices
        .into_iter()
        .find(|choice| choice.identity == YesNo::Yes)
        .expect("the published placement names Yes")
        .area;
    assert_eq!(
        session.handle_event(click(yes.right() - 1, yes.y), NOW),
        Redraw::Needed
    );
    assert_eq!(message(&session), CONFIRMED);
}

#[test]
fn confirmation_pointer_consumes_popup_background_and_outside_input() {
    let mut session = with_text(&["alpha", "beta", "gamma"]);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    let _ = draw(&session);
    let placement = session
        .confirmation
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the frame publishes a placement");
    let focused = session.windows.focused_window();
    let before_view = session
        .windows
        .state(focused)
        .expect("the focused window has visible state");
    let cells = [
        CellPosition::new(placement.rail.x, placement.rail.y),
        CellPosition::new(placement.content.x, placement.popup.y),
        CellPosition::new(placement.popup.x.saturating_sub(1), placement.popup.y),
    ];

    for cell in cells {
        for action in [
            PointerAction::Motion,
            PointerAction::Press(PointerButton::Right),
            PointerAction::Release(PointerButton::Left),
            PointerAction::Drag(PointerButton::Left),
            PointerAction::Wheel(
                PointerWheel::new(PointerWheelDirection::Down, 1)
                    .expect("one wheel tick is bounded"),
            ),
        ] {
            assert_eq!(
                session.handle_event(pointer_action(cell.column(), cell.row(), action), NOW),
                Redraw::Skipped
            );
            assert_eq!(question(&session), "Delete one entry");
            assert_eq!(
                session.windows.state(focused),
                Some(before_view),
                "dialog input changes no background cursor or viewport"
            );
        }
    }
}

#[test]
fn confirmation_pointer_needs_a_current_successful_frame() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(session.handle_event(click(20, 5), NOW), Redraw::Skipped);
    assert_eq!(question(&session), "Delete one entry");

    let _ = draw(&session);
    let choice = session
        .confirmation
        .as_ref()
        .and_then(OpenQuestion::placement)
        .expect("the frame publishes a placement")
        .choices[0]
        .area;
    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 60,
                rows: 15,
            },
            NOW,
        ),
        Redraw::Needed
    );
    assert!(
        session
            .confirmation
            .as_ref()
            .and_then(OpenQuestion::placement)
            .is_none(),
        "resize invalidates the old published placement"
    );
    assert_eq!(
        session.handle_event(click(choice.x, choice.y), NOW),
        Redraw::Skipped
    );
    assert_eq!(question(&session), "Delete one entry");
}

#[test]
fn a_too_small_confirmation_frame_publishes_no_pointer_placement() {
    let mut session = session(4, 3);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    let _ = draw(&session);
    assert!(
        session
            .confirmation
            .as_ref()
            .and_then(OpenQuestion::placement)
            .is_none()
    );
    assert_eq!(session.handle_event(click(1, 1), NOW), Redraw::Skipped);
    assert_eq!(question(&session), "Delete one entry");
}

#[test]
fn confirmation_navigation_and_enter_use_the_focused_choice() {
    for code in [KeyCode::Left, KeyCode::Up] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        assert_eq!(press_code(&mut session, code), Redraw::Needed);
        assert_eq!(focused_answer(&session), Some(YesNo::Yes));
        press_code(&mut session, KeyCode::Enter);
        assert_eq!(message(&session), CONFIRMED);
    }
    for code in [KeyCode::Right, KeyCode::Down] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        press_code(&mut session, KeyCode::Left);
        assert_eq!(press_code(&mut session, code), Redraw::Needed);
        assert_eq!(focused_answer(&session), Some(YesNo::No));
        press_code(&mut session, KeyCode::Enter);
        assert_eq!(message(&session), "");
    }
}

#[test]
fn confirmation_cancel_keys_choose_no() {
    for key in [Key::plain(KeyCode::Esc), Key::ctrl(KeyCode::Char('c'))] {
        let mut session = session(40, 10);
        session.open_confirmation("Delete one entry", ConfirmedAction::Report);
        press_code(&mut session, KeyCode::Left);
        assert_eq!(
            session.handle_event(TerminalEvent::Key(key), NOW),
            Redraw::Needed
        );
        assert_eq!(message(&session), "");
        assert_eq!(question(&session), "");
    }
}

#[test]
fn open_confirmation_consumes_unknown_keys_paste_and_preserves_prompt() {
    let mut session = session(40, 10);
    press(&mut session, '/');
    type_keys(&mut session, "al");
    session.open_confirmation("Overwrite one entry", ConfirmedAction::Report);

    for code in [KeyCode::Tab, KeyCode::Backspace, KeyCode::PageDown] {
        assert_eq!(press_code(&mut session, code), Redraw::Skipped);
        assert_eq!(prompt_text(&session), "al");
        assert_eq!(question(&session), "Overwrite one entry");
    }
    let paste = PasteText::new("pasted").expect("the paste is bounded");
    assert_eq!(
        session.handle_event(TerminalEvent::Paste(paste), NOW),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "al");
    assert_eq!(question(&session), "Overwrite one entry");
    assert_eq!(
        session.handle_event(TerminalEvent::Unsupported, NOW),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "al");
    assert_eq!(question(&session), "Overwrite one entry");

    press(&mut session, 'n');
    assert_eq!(prompt_text(&session), "al");
    type_keys(&mut session, "pha");
    assert_eq!(prompt_text(&session), "alpha");
}

#[test]
fn resize_preserves_the_open_confirmation_and_safe_focus() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);

    assert_eq!(
        session.handle_event(
            TerminalEvent::Resize {
                columns: 60,
                rows: 15,
            },
            NOW,
        ),
        Redraw::Needed
    );
    assert_eq!(question(&session), "Delete one entry");
    assert_eq!(focused_answer(&session), Some(YesNo::No));
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(message(&session), "");
}

#[test]
fn a_second_question_is_refused_while_one_waits() {
    let mut session = session(40, 10);
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);
    assert_eq!(
        session.open_confirmation("Delete two entries", ConfirmedAction::Report),
        ConfirmationRequest::Refused
    );
    press(&mut session, 'y');
    assert_eq!(message(&session), CONFIRMED);
}

#[test]
fn a_search_without_a_match_reports_it_and_keeps_the_cursor() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, '/');
    type_keys(&mut session, "zeta");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(message(&session), "no match");
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_new_command_clears_the_previous_message() {
    let mut session = session(60, 10);
    press(&mut session, 'u');
    assert_eq!(message(&session), "no further change");
    press(&mut session, 'j');
    assert_eq!(message(&session), "");
}

#[test]
fn an_exhausted_history_reports_instead_of_changing_the_buffer() {
    let mut session = session(40, 10);
    press(&mut session, 'u');
    assert_eq!(message(&session), "no further change");
    assert_eq!(session.buffer().to_string(), "\n");
}

#[test]
fn a_terminal_resize_keeps_every_window_identity() {
    let mut session = session(80, 24);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let before = session.windows().window_ids();

    session.handle_event(
        TerminalEvent::Resize {
            columns: 50,
            rows: 12,
        },
        NOW,
    );
    assert_eq!(session.windows().window_ids(), before);
    assert_eq!(session.area(), Rect::new(0, 0, 50, 12));
}

#[test]
fn the_viewport_follows_the_text_area_instead_of_the_window_rectangle() {
    let mut session = session(40, 12);
    press(&mut session, 'i');
    for index in 0..40 {
        if index > 0 {
            press_code(&mut session, KeyCode::Enter);
        }
        type_keys(&mut session, &format!("line{index}"));
    }
    press_code(&mut session, KeyCode::Esc);

    // The terminal holds twelve rows: one winbar, nine text rows, one
    // statusline, and one message line. The viewport must report the nine text
    // rows, so the scroll margin applies to the cells that the reader sees.
    let window = session.windows().focused_window();
    let viewport = session
        .windows()
        .viewport(window)
        .expect("the focused window is always visible");
    assert_eq!(viewport.height_rows().get(), 9);
    assert_eq!(
        viewport.width_cells().get(),
        34,
        "the gutter takes five cells and the scrollbar takes one cell"
    );
    // The cursor sits on the last line, so the view keeps it visible.
    assert!(viewport.first_line() + 9 > 39);
}

/// Creates a session over real files that has no state directory.
pub(super) fn file_session(root: &Path) -> Session {
    Session::new(
        Rect::new(0, 0, 80, 24),
        EditorSettings::default(),
        test_root(root.to_path_buf()),
    )
}

/// Refuses every queued language request, like an editor without a server.
///
/// The event loop performs the same step, so a save that waits for a formatter
/// continues instead of stalling. See `docs/language-services.md`.
pub(super) fn refuse_language_requests(session: &mut Session) {
    asks_a_question(session);
}

/// Refuses every queued request and reports whether one asked a question.
///
/// A save that formats first asks its language server before it writes, so the
/// answer distinguishes a formatting save from a plain save.
fn asks_a_question(session: &mut Session) -> bool {
    let mut asked = false;
    while let Some(request) = session.take_language_request() {
        asked |= request.kind() == LanguageRequestKind::Query;
        let _ = session.apply_language_dispatch(&request, Err(LspError::NoServerDeclared));
    }
    asked
}

/// Refuses every queued language request with one typed language state.
///
/// The editor reports each normal state once, so a test that proves the report
/// hands the same state to every queued request.
fn refuse_language_requests_with(session: &mut Session, state: impl Fn() -> LspError) {
    while let Some(request) = session.take_language_request() {
        let _ = session.apply_language_dispatch(&request, Err(state()));
    }
}

/// Changes the buffer while a closing save runs.
///
/// No key can do that (D-017), so the helper hides the save from the hold.
fn edit_behind_save(session: &mut Session, edit: impl FnOnce(&mut Session)) {
    let pending = session.file_pending.take();
    edit(session);
    session.file_pending = pending;
}

/// Moves the focus by something other than a key, which the hold would keep.
fn move_focus(session: &mut Session, command: Command) {
    let _ = session.windows.apply(command);
    session.follow_focused_window();
}

/// Runs the queued file request, like the event loop and the worker service.
pub(super) fn run_file_request(session: &mut Session) {
    refuse_language_requests(session);
    let request = session
        .take_file_request()
        .expect("the transition queued one file request");
    let _ = session.apply_file_result(request.run());
}

#[test]
fn initial_open_replaces_the_pristine_construction_scratch() {
    let directory = TempDir::new("session-initial-open");
    let path = directory.write("message.txt", "edit me\n");
    let mut session = file_session(&directory.path);
    let scratch = session.active();

    let _ = session.open_initial(WorktreeRelativePath::new("message.txt").unwrap());
    run_file_request(&mut session);

    assert_eq!(session.buffers().len(), 1);
    assert!(session.buffers().get(scratch).is_none());
    assert_eq!(session.active_buffer().path(), Some(path.as_path()));

    let _ = session.apply_command(Command::SaveBufferAndClose, None, None, NOW);
    run_file_request(&mut session);
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_key_before_the_startup_file_loads_changes_that_file() {
    let directory = TempDir::new("session-initial-open-early-key");
    directory.write("message.txt", "edit me\n");
    let mut session = file_session(&directory.path);

    let _ = session.open_initial(WorktreeRelativePath::new("message.txt").unwrap());
    type_keys(&mut session, "ix");
    press_code(&mut session, KeyCode::Esc);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffers().len(), 1);
    assert_eq!(session.buffer().to_string(), "xedit me\n");
}

#[test]
fn failed_initial_open_retains_the_construction_scratch() {
    let directory = TempDir::new("session-failed-initial-open");
    directory.dir("docs");
    let mut session = file_session(&directory.path);
    let scratch = session.active();

    let _ = session.open_initial(WorktreeRelativePath::new("docs").unwrap());
    run_file_request(&mut session);

    assert_eq!(session.buffers().len(), 1);
    assert_eq!(session.active(), scratch);
    assert_eq!(session.active_buffer().name(), "[Scratch]");
}

fn run_recovery_work(session: &mut Session) {
    while let Some(checkpoint) = session.take_recovery_checkpoint() {
        let _ = session.apply_recovery_checkpoint(checkpoint.run());
    }
}

/// Returns the text that one job writes.
fn written(checkpoint: &RecoveryCheckpoint) -> &RecoveryRecord {
    match &checkpoint.step.change {
        Change::Write(record) => record,
        Change::Keep | Change::Delete => panic!("the job writes a record"),
    }
}

/// Opens one file of a session that keeps recovery records below `state`, for
/// a host that asks about them itself.
pub(super) fn recovery_session(directory: &TempDir, path: &Path) -> Session {
    let mut session = Session::new_with_registry_and_presentation(
        Rect::new(0, 0, 80, 24),
        EditorSettings::default(),
        test_root(directory.path.clone()),
        kvim_input::Registry::first_release(),
        crate::embed::EditorPresentation::default().recovery_question(false),
    )
    .with_state_directory(directory.join("state"));
    session.open_path(path.to_path_buf());
    run_file_request(&mut session);
    session
}

/// Returns the texts of every record below `state`, in name order.
pub(super) fn recovery_texts(directory: &TempDir) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(directory.join("state/kvim/recovery")) else {
        return Vec::new();
    };
    let mut records: Vec<(String, String)> = entries
        .map(|entry| entry.expect("the recovery directory is readable").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "kvr"))
        .map(|path| {
            let bytes = std::fs::read(&path).expect("the record is readable");
            // The text sits before its trailing hash.
            let text = String::from_utf8_lossy(&bytes[..bytes.len() - 8]).into_owned();
            let name = path.file_name().expect("a record has a name");
            (name.to_string_lossy().into_owned(), text)
        })
        .collect();
    // The plain name comes before the numbered ones.
    records.sort_by_key(|(name, _)| (name.len(), name.clone()));
    records
}

pub(super) fn holds_texts(directory: &TempDir, expected: &[&str]) {
    let records = recovery_texts(directory);
    assert!(
        records.len() == expected.len()
            && records
                .iter()
                .zip(expected)
                .all(|((_, text), expected)| text.ends_with(expected)),
        "expected {expected:?}, found {records:?}"
    );
}

fn record_path_of(directory: &TempDir, session: &Session) -> PathBuf {
    let target = session
        .active_buffer()
        .target()
        .expect("the active buffer has a target");
    recovery_record_path(&directory.join("state"), target)
}

fn holds_texts_of_any_name(directory: &TempDir, expected: &[&str]) {
    let records = recovery_texts(directory);
    assert!(
        records.len() == expected.len()
            && expected
                .iter()
                .all(|expected| records.iter().any(|(_, text)| text.ends_with(expected))),
        "expected {expected:?}, found {records:?}"
    );
}

fn write_recovery_for_open_file(
    directory: &TempDir,
    target_path: &Path,
    baseline: RecoveryBaseline,
    recovered: &str,
) -> PathBuf {
    let mut first = file_session(&directory.path).with_state_directory(directory.join("state"));
    first.open_path(target_path.to_path_buf());
    run_file_request(&mut first);
    let target = first
        .active_buffer()
        .target()
        .expect("the file open resolved one target")
        .clone();
    let record = RecoveryRecord::new(
        &target,
        baseline,
        BufferRevision::from_parts(1, 7),
        recovered.to_owned(),
        1024,
        1024,
    )
    .expect("the test recovery text fits");
    let path = recovery_record_path(&directory.join("state"), &target);
    assert!(matches!(
        write_recovery_record(&path, &record),
        DurableOutcome::Committed(())
    ));
    path
}

#[test]
fn restore_is_one_undo_step_for_every_file_state() {
    for (disk, expected) in [
        (Some("disk\n"), RecoveryStatus::Current),
        (Some("newer\n"), RecoveryStatus::FileChanged),
        (None, RecoveryStatus::FileGone),
    ] {
        let directory = TempDir::new("session-recovery-restore");
        let path = directory.write("main.rs", "disk\n");
        write_recovery_for_open_file(
            &directory,
            &path,
            RecoveryBaseline::saved("disk\n"),
            "recovered\n",
        );
        match disk {
            Some(text) => std::fs::write(&path, text).expect("the test changes the file"),
            None => std::fs::remove_file(&path).expect("the test removes the file"),
        }
        let mut session = recovery_session(&directory, &path);
        let opened = session.buffer().to_string();
        let identity = session
            .pending_recovery()
            .expect("recovery asks for a choice");
        assert_eq!(session.recovery_candidates()[0].1, expected);

        session
            .decide_recovery(&identity, RecoveryDecision::Restore)
            .expect("the candidate is listed");
        run_recovery_work(&mut session);

        assert_eq!(session.buffer().to_string(), "recovered\n");
        assert!(session.buffer().is_modified());
        assert!(session.pending_recovery().is_none());
        // The restored record is the record of this session now.
        holds_texts(&directory, &["recovered\n"]);
        press(&mut session, 'u');
        assert_eq!(session.buffer().to_string(), opened);
        run_recovery_work(&mut session);
        holds_texts(&directory, &[]);
    }
}

#[test]
fn an_undecided_record_stays_through_edit_save_reload_and_forced_quit() {
    let directory = TempDir::new("session-recovery-later");
    let path = directory.write("main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = recovery_session(&directory, &path);
    let identity = session.pending_recovery().expect("the record is listed");
    session
        .decide_recovery(&identity, RecoveryDecision::Defer)
        .expect("the candidate is listed");

    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n", "Adisk\n"]);

    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    run_file_request(&mut session);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);

    type_keys(&mut session, "iB");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    run_command(&mut session, "e!");
    run_file_request(&mut session);
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);

    type_keys(&mut session, "iC");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    run_command(&mut session, "q!");
    run_recovery_work(&mut session);
    holds_texts(&directory, &["recovered\n"]);
}

#[test]
fn a_save_deletes_the_record_only_after_a_durable_rename() {
    for (failure, records) in [
        (DirectorySyncFailure::Unsupported, &[][..]),
        (DirectorySyncFailure::Failed, &["Aone\n"][..]),
    ] {
        let directory = TempDir::new("session-recovery-directory-sync");
        let path = directory.write("main.rs", "one\n");
        let mut session = recovery_session(&directory, &path);
        type_keys(&mut session, "iA");
        press_code(&mut session, KeyCode::Esc);
        run_recovery_work(&mut session);

        press_ctrl(&mut session, 's');
        refuse_language_requests(&mut session);
        fail_next_save_directory_sync(failure);
        run_file_request(&mut session);
        run_recovery_work(&mut session);

        holds_texts(&directory, records);
        assert_eq!(session.buffer().is_modified(), !records.is_empty());
    }
}

#[test]
fn a_language_notice_leaves_a_warning_on_the_message_line() {
    let directory = TempDir::new("session-recovery-notice");
    let path = directory.write("a.txt", "disk\n");
    let _first = recovery_session(&directory, &path);
    let mut second = recovery_session(&directory, &path);

    refuse_language_requests_with(&mut second, || LspError::NoServerDeclared);

    assert_eq!(message(&second), "a.txt is open in another kvim process");
    assert!(
        second
            .log
            .snapshot()
            .contains("no language server serves this buffer")
    );
}

#[test]
fn undo_to_the_saved_text_deletes_the_record_and_redo_writes_it() {
    let directory = TempDir::new("session-recovery-undo");
    let path = directory.write("main.rs", "one\n");
    let mut session = recovery_session(&directory, &path);
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    press(&mut session, 'u');
    run_recovery_work(&mut session);
    holds_texts(&directory, &[]);

    press_ctrl(&mut session, 'r');
    run_recovery_work(&mut session);
    holds_texts(&directory, &["Aone\n"]);
}

#[test]
fn a_rename_moves_the_own_and_the_undecided_record() {
    let directory = TempDir::new("session-recovery-rename");
    let path = directory.write("main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = recovery_session(&directory, &path);
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);
    let moved = directory.join("moved.rs");
    std::fs::rename(&path, &moved).expect("the test renames the file");

    let buffer = session.active();
    let _ = session.apply_workspace_result(WorkspaceResult::Mutated {
        outcome: DurableOutcome::Committed(MutationOutcome {
            replaced: Vec::new(),
            updates: vec![BufferPathUpdate {
                buffer,
                path: moved.clone(),
            }],
            changed: Vec::new(),
            selection: None,
            moved: Vec::new(),
        }),
    });
    run_recovery_work(&mut session);

    // Both records left the old path, and no further edit was needed.
    drop(session);
    let reopened = recovery_session(&directory, &moved);
    assert_eq!(reopened.recovery_candidates().len(), 2);
    holds_texts_of_any_name(&directory, &["Adisk\n", "recovered\n"]);
    let identity = reopened.pending_recovery().expect("the records moved");
    assert_eq!(identity.path().as_path(), Path::new("moved.rs"));
}

#[test]
fn two_sessions_on_one_file_keep_their_own_records() {
    let directory = TempDir::new("session-recovery-two");
    let path = directory.write("main.rs", "disk\n");
    let mut first = recovery_session(&directory, &path);
    type_keys(&mut first, "iA");
    run_recovery_work(&mut first);

    let mut second = recovery_session(&directory, &path);
    assert_eq!(message(&second), "main.rs is open in another kvim process");
    assert!(
        second.pending_recovery().is_none(),
        "a record of a living session is no crash record"
    );
    type_keys(&mut second, "iB");
    run_recovery_work(&mut second);
    holds_texts(&directory, &["Adisk\n", "Bdisk\n"]);
}

#[test]
fn a_decision_on_a_taken_or_missing_record_is_refused() {
    let directory = TempDir::new("session-recovery-refused");
    let path = directory.write("main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut first = recovery_session(&directory, &path);
    let mut second = recovery_session(&directory, &path);
    let identity = second.pending_recovery().expect("the record is listed");
    let holder = first.pending_recovery().expect("the record is listed");
    first
        .decide_recovery(&holder, RecoveryDecision::Restore)
        .expect("the candidate is listed");
    run_recovery_work(&mut first);

    assert_eq!(
        refusal(&mut second, &identity, RecoveryDecision::Discard),
        RecoveryRefused::Held
    );
    // The restored record belongs to the first session, so its discarded
    // changes take the record with them.
    run_command(&mut first, "q!");
    run_recovery_work(&mut first);
    holds_texts(&directory, &[]);
    assert_eq!(
        refusal(&mut second, &identity, RecoveryDecision::Restore),
        RecoveryRefused::Gone
    );
    assert_eq!(second.buffer().to_string(), "disk\n");
}

/// Runs one accepted decision and returns why its file work refused it.
fn refusal(
    session: &mut Session,
    identity: &RecoveryIdentity,
    decision: RecoveryDecision,
) -> RecoveryRefused {
    session
        .decide_recovery(identity, decision)
        .expect("the candidate is listed");
    run_recovery_work(session);
    while let Some(published) = session.take_event() {
        if let EditorEvent::RecoveryDecided {
            outcome: Err(refused),
            ..
        } = published.event
        {
            return refused;
        }
    }
    panic!("the decision was not refused");
}

#[test]
fn a_file_without_a_free_name_edits_without_protection() {
    let directory = TempDir::new("session-recovery-full");
    let path = directory.write("main.rs", "disk\n");
    let sessions: Vec<Session> = (0..RECOVERY_NAMES_MAX)
        .map(|_| {
            let mut session = recovery_session(&directory, &path);
            type_keys(&mut session, "iA");
            run_recovery_work(&mut session);
            session
        })
        .collect();

    let mut session = recovery_session(&directory, &path);
    assert_eq!(
        message(&session),
        "main.rs holds 8 recovery records; new edits have no crash protection until you \
         restore or discard one with :recover"
    );
    type_keys(&mut session, "iB");
    run_recovery_work(&mut session);
    assert_eq!(session.buffer().to_string(), "Bdisk\n");
    holds_texts(&directory, &["Adisk\n"; RECOVERY_NAMES_MAX as usize]);
    drop(sessions);
}

#[test]
fn a_recovery_decision_answers_only_its_own_editor_and_candidate() {
    let directory = TempDir::new("session-recovery-address");
    let path = directory.write("main.rs", "disk\n");
    let record_path = write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut settings = EditorSettings::default();
    settings.files.recovery_max_bytes = 4;
    let mut bounded = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    )
    .with_state_directory(directory.join("state"));
    bounded.open_path(path.clone());
    run_file_request(&mut bounded);
    assert!(bounded.pending_recovery().is_none());
    assert!(record_path.exists());
    drop(bounded);

    let mut session = recovery_session(&directory, &path);
    let identity = session.pending_recovery().expect("the record is listed");
    let mut wrong = identity.clone();
    wrong.instance = EditorInstanceId::allocate();
    assert_eq!(
        session.decide_recovery(&wrong, RecoveryDecision::Defer),
        Err(RecoveryDecisionError::WrongInstance)
    );
    wrong = identity.clone();
    wrong.serial += 1;
    assert_eq!(
        session.decide_recovery(&wrong, RecoveryDecision::Discard),
        Err(RecoveryDecisionError::Stale)
    );
    assert!(record_path.exists());

    session
        .decide_recovery(&identity, RecoveryDecision::Discard)
        .expect("the candidate is listed");
    run_recovery_work(&mut session);
    assert!(!record_path.exists());
    assert_eq!(session.buffer().to_string(), "disk\n");
}

#[test]
fn recovery_checkpoints_submit_once_and_coalesce_the_newest_pending_edit() {
    let directory = TempDir::new("session-recovery-coalescing");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);

    press(&mut session, 'i');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "a command that changes no text queues no checkpoint"
    );
    press(&mut session, 'a');
    let first = session
        .take_recovery_checkpoint()
        .expect("the first accepted edit queues immediately");
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "one active checkpoint is submitted once"
    );
    press(&mut session, 'b');
    press(&mut session, 'c');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "new edits coalesce while the active checkpoint runs"
    );

    let first_revision = written(&first).revision();
    let _ = session.apply_recovery_checkpoint(first.run());
    let pending = session
        .take_recovery_checkpoint()
        .expect("completion releases the newest pending checkpoint");
    assert!(written(&pending).revision() > first_revision);
    assert_eq!(written(&pending).text(), "abcone\n");
}

#[test]
fn lifecycle_cleanup_removes_records_only_after_current_save_or_destructive_discard() {
    for action in ["save", "reload", "quit-all", "forced-quit"] {
        let directory = TempDir::new("session-recovery-lifecycle-cleanup");
        let path = directory.write("main.rs", "one\n");
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        session.open_path(path);
        run_file_request(&mut session);
        press(&mut session, 'i');
        press(&mut session, 'a');
        press_code(&mut session, KeyCode::Esc);
        let checkpoint = session.take_recovery_checkpoint().unwrap();
        let record_path = record_path_of(&directory, &session);
        let _ = session.apply_recovery_checkpoint(checkpoint.run());
        assert!(record_path.exists());

        match action {
            "save" => {
                press_ctrl(&mut session, 's');
                run_file_request(&mut session);
            }
            "reload" => {
                run_command(&mut session, "e");
                answer(&mut session, "y");
                run_file_request(&mut session);
            }
            "quit-all" => run_command(&mut session, "qa!"),
            "forced-quit" => run_command(&mut session, "q!"),
            _ => unreachable!(),
        }
        run_recovery_work(&mut session);
        assert!(
            !record_path.exists(),
            "{action} removes the recovery record"
        );
        assert!(session.pending_recovery().is_none());
    }
}

#[test]
fn cancelled_reload_and_quit_keep_the_recovery_record() {
    for action in ["reload", "quit"] {
        let directory = TempDir::new("session-recovery-lifecycle-cancel");
        let path = directory.write("main.rs", "one\n");
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        session.open_path(path);
        run_file_request(&mut session);
        press(&mut session, 'i');
        press(&mut session, 'a');
        press_code(&mut session, KeyCode::Esc);
        let checkpoint = session.take_recovery_checkpoint().unwrap();
        let record_path = record_path_of(&directory, &session);
        let _ = session.apply_recovery_checkpoint(checkpoint.run());

        if action == "reload" {
            run_command(&mut session, "e");
            answer(&mut session, "n");
        } else {
            run_command(&mut session, "q");
        }

        assert!(record_path.exists(), "cancelled {action} keeps recovery");
        assert!(session.take_recovery_checkpoint().is_none());
    }
}

#[test]
fn failed_save_preserves_the_committed_recovery_record() {
    let directory = TempDir::new("session-recovery-failed-save");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();
    let record_path = record_path_of(&directory, &session);
    let _ = session.apply_recovery_checkpoint(checkpoint.run());
    std::fs::write(path, "external\n").expect("the test changes the file");

    press_ctrl(&mut session, 's');
    run_file_request(&mut session);

    assert!(session.buffer().is_modified());
    assert!(record_path.exists());
    assert!(session.take_recovery_checkpoint().is_none());
}

#[test]
fn stale_save_keeps_a_newer_checkpoint_instead_of_deleting_recovery() {
    let directory = TempDir::new("session-recovery-stale-save-cleanup");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let save = session.take_file_request().unwrap().run();
    press(&mut session, 'b');
    let _ = session.apply_file_result(save);

    let newest = session
        .take_recovery_checkpoint()
        .expect("the stale save retains the newer live edit");
    assert_eq!(
        written(&newest).baseline(),
        &RecoveryBaseline::saved("aone\n")
    );
}

#[test]
fn a_clean_window_close_does_not_discard_a_recovery_candidate() {
    let directory = TempDir::new("session-recovery-clean-close");
    let path = directory.write("main.rs", "disk\n");
    let record_path = write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);

    run_command(&mut session, "q");
    run_recovery_work(&mut session);

    assert!(record_path.exists());
}

#[test]
fn cleanup_failure_warns_without_changing_the_successful_save_fact() {
    let directory = TempDir::new("session-recovery-cleanup-failure");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    run_recovery_work(&mut session);
    press_ctrl(&mut session, 's');
    run_file_request(&mut session);
    let cleanup = session.take_recovery_checkpoint().unwrap();
    let record_path = record_path_of(&directory, &session);
    std::fs::remove_file(&record_path).expect("the test wrote the record");
    std::fs::create_dir_all(&record_path).expect("the test blocks record deletion");
    let _ = session.apply_recovery_checkpoint(cleanup.run());

    assert!(!session.buffer().is_modified(), "the save remains current");
    assert!(message(&session).contains("written"));
    assert!(session.log.snapshot().contains("recovery"));
}

#[test]
fn save_keeps_an_active_checkpoint_as_the_barrier_for_a_newer_edit() {
    let directory = TempDir::new("session-recovery-save-barrier");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    press(&mut session, 'b');
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "the pre-save checkpoint remains the ordering barrier"
    );

    let _ = session.apply_recovery_checkpoint(active.run());
    let newest = session
        .take_recovery_checkpoint()
        .expect("the post-save edit follows the completed checkpoint");
    assert_eq!(written(&newest).text(), "abone\n");
    assert_eq!(
        written(&newest).baseline(),
        &RecoveryBaseline::saved("aone\n"),
        "the successor uses the new saved baseline"
    );
}

#[test]
fn clean_save_suppresses_obsolete_work_after_the_active_completion() {
    let directory = TempDir::new("session-recovery-clean-save");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.apply_recovery_checkpoint(active.run());
    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the clean save orders cleanup after the active write");
    let _ = session.apply_recovery_checkpoint(cleanup.run());

    assert!(session.take_recovery_checkpoint().is_none());
    assert!(!session.has_queued_recovery_work());
    assert!(!session.has_submitted_recovery_work());
}

#[test]
fn path_retarget_keeps_the_active_checkpoint_as_the_new_target_barrier() {
    let directory = TempDir::new("session-recovery-retarget-barrier");
    let path = directory.write("main.rs", "one\n");
    let moved = directory.join("moved.rs");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let buffer = session.active();
    let active = session.take_recovery_checkpoint().unwrap();

    let _ = session.apply_workspace_result(WorkspaceResult::Mutated {
        outcome: DurableOutcome::Committed(MutationOutcome {
            replaced: Vec::new(),
            updates: vec![BufferPathUpdate {
                buffer,
                path: moved.clone(),
            }],
            changed: Vec::new(),
            selection: None,
            moved: Vec::new(),
        }),
    });
    press(&mut session, 'b');
    assert!(session.take_recovery_checkpoint().is_none());

    let _ = session.apply_recovery_checkpoint(active.run());
    let newest = session
        .take_recovery_checkpoint()
        .expect("the retargeted edit follows the old-target checkpoint");
    assert_eq!(newest.step.target, moved);
    assert_eq!(written(&newest).text(), "abone\n");
}

#[test]
fn unload_with_active_recovery_work_removes_bookkeeping_on_completion() {
    let directory = TempDir::new("session-recovery-unload-barrier");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_code(&mut session, KeyCode::Esc);
    let buffer = session.active();
    let active = session.take_recovery_checkpoint().unwrap();

    press(&mut session, 'u');
    assert!(!session.buffer().is_modified());
    type_keys(&mut session, " x");
    assert_ne!(session.active(), buffer);
    assert!(
        session
            .recovery
            .lanes
            .contains_key(&RecoveryLane::Buffer(buffer))
    );

    let _ = session.apply_recovery_checkpoint(active.run());
    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the unload orders cleanup after the active write");
    let _ = session.apply_recovery_checkpoint(cleanup.run());
    assert!(
        !session
            .recovery
            .lanes
            .contains_key(&RecoveryLane::Buffer(buffer))
    );
}

#[test]
fn cancelled_recovery_submission_preserves_successor_delete_intent() {
    let directory = TempDir::new("session-recovery-cancelled-delete");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.refuse_recovery_checkpoint(active, RecoverySubmissionFailure::Cancelled);

    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the cancelled active write preserves its cleanup successor");
    assert!(matches!(cleanup.step.change, Change::Delete));
}

#[test]
fn failed_recovery_job_preserves_successor_delete_intent() {
    let directory = TempDir::new("session-recovery-failed-delete");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let buffer = session.active();
    let _active = session.take_recovery_checkpoint().unwrap();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    let _ = session.fail_recovery_checkpoint(RecoveryLane::Buffer(buffer), "passed its deadline");

    let cleanup = session
        .take_recovery_checkpoint()
        .expect("the failed active write preserves its cleanup successor");
    assert!(matches!(cleanup.step.change, Change::Delete));
}

#[test]
fn saturated_recovery_checkpoint_stays_queued_for_a_later_dispatch() {
    let directory = TempDir::new("session-recovery-failure");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();

    let _ = session.refuse_recovery_checkpoint(checkpoint, RecoverySubmissionFailure::Saturated);
    assert!(
        session.take_recovery_checkpoint().is_some(),
        "capacity saturation keeps the checkpoint ready for later driver progress"
    );
    assert!(session.take_recovery_checkpoint().is_none());
}

#[test]
fn recovery_checkpoints_are_independent_between_buffers() {
    let directory = TempDir::new("session-recovery-buffers");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(first_path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    press_code(&mut session, KeyCode::Esc);
    let first = session.take_recovery_checkpoint().unwrap();

    session.open_path(second_path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'b');
    press_code(&mut session, KeyCode::Esc);
    let second = session.take_recovery_checkpoint().unwrap();
    assert_ne!(first.lane(), second.lane());

    let _ = session.apply_recovery_checkpoint(second.run());
    let _ = session.apply_recovery_checkpoint(first.run());
}

#[test]
fn wrong_instance_recovery_completion_cannot_advance_checkpoint_state() {
    let directory = TempDir::new("session-recovery-instance");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path);
    run_file_request(&mut session);
    press(&mut session, 'i');
    press(&mut session, 'a');
    let checkpoint = session.take_recovery_checkpoint().unwrap();
    let mut result = checkpoint.run();
    result.instance = EditorInstanceId::allocate();

    let _ = session.apply_recovery_checkpoint(result);
    assert!(
        session.take_recovery_checkpoint().is_none(),
        "a wrong-instance completion leaves the active checkpoint submitted"
    );
}

#[test]
fn a_path_opens_one_buffer_and_ctrl_s_writes_it() {
    let directory = TempDir::new("session-save");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    assert_eq!(
        session.buffers().len(),
        2,
        "the file joins the scratch buffer"
    );
    assert_eq!(session.buffer().to_string(), "fn main() {}\n");
    assert_eq!(session.active_buffer().name(), "main.rs");
    assert!(!session.buffer().is_modified());

    press(&mut session, 'i');
    type_keys(&mut session, "// note");
    press_code(&mut session, KeyCode::Enter);
    assert!(session.buffer().is_modified());

    // `Ctrl-S` saves from every mode and forces no mode transition.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert_eq!(session.mode(), Mode::Insert);
    run_file_request(&mut session);
    assert_eq!(session.mode(), Mode::Insert);
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "// note\nfn main() {}\n"
    );
    assert!(
        !session.buffer().is_modified(),
        "a successful save clears the dirty state"
    );

    // The saved buffer leaves the editor without a refusal.
    press(&mut session, ':');
    type_keys(&mut session, "q");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_path_outside_the_explicit_worktree_starts_no_file_operation() {
    let directory = TempDir::new("session-confined-root");
    let outside = TempDir::new("session-confined-outside");
    let path = outside.write("main.rs", "outside\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);

    assert!(session.take_file_request().is_none());
    assert_eq!(session.buffers().len(), 1);
    assert_eq!(session.buffer().to_string(), "\n");
    assert!(session.message().is_some_and(|message| {
        message
            .text()
            .ends_with(": the path is outside the worktree")
    }));
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
}

#[test]
fn current_directory_components_open_from_the_cli_and_edit_command() {
    let directory = TempDir::new("session-current-directory-path");
    directory.write("main.rs", "main\n");
    directory.write("other.rs", "other\n");
    let mut session = file_session(&directory.path);

    session.open_path(PathBuf::from("./main.rs"));
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "main\n");

    press(&mut session, ':');
    type_keys(&mut session, "e ./other.rs");
    press_code(&mut session, KeyCode::Enter);
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "other\n");
}

#[test]
fn one_file_reaches_one_buffer_however_the_user_spells_its_path() {
    use std::os::unix::fs::symlink;

    let directory = TempDir::new("session-duplicate");
    let path = directory.write("main.rs", "one\n");
    let link = directory.join("linked.rs");
    symlink("main.rs", &link).expect("the temporary directory supports links");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    let first = session.active();
    let loaded_path = session
        .active_buffer()
        .path()
        .expect("the buffer holds the file")
        .to_path_buf();

    let remaining = BUFFERS_MAX - session.buffers().len();
    for index in 0..remaining {
        let other = directory.write(&format!("other-{index}.rs"), "other\n");
        session.open_path(other);
        run_file_request(&mut session);
    }
    assert_eq!(session.buffers().len(), BUFFERS_MAX);

    // The canonical display path reuses the buffer without a filesystem read,
    // even when no new buffer can enter the list.
    session.open_path(loaded_path);
    assert!(session.take_file_request().is_none());
    assert_eq!(session.active(), first);

    // A contained symbolic-link spelling also deduplicates after its read at
    // capacity, because publication checks identity before insertion.
    session.open_path(link);
    run_file_request(&mut session);
    assert_eq!(session.active(), first);
    assert_eq!(session.buffers().len(), BUFFERS_MAX);
}

#[test]
fn a_conflict_keeps_the_buffer_dirty_and_usable() {
    let directory = TempDir::new("session-conflict");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "two");
    press_code(&mut session, KeyCode::Esc);

    std::fs::write(&path, "another program wrote this\n").expect("the file is writable");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);

    assert_eq!(
        question(&session),
        "main.rs changed on disk. Overwrite it? (y/n)"
    );
    press(&mut session, 'n');
    assert_eq!(question(&session), "");
    assert!(
        session.take_file_request().is_none(),
        "the answer no writes nothing"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "another program wrote this\n",
        "a conflict never overwrites the file"
    );
    assert!(session.buffer().is_modified());

    // The buffer stays usable after the refused save.
    press(&mut session, 'o');
    type_keys(&mut session, "three");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "twoone\nthree\n");
}

#[cfg(unix)]
#[test]
fn a_confinement_failure_writes_nothing_and_keeps_the_live_buffer_dirty() {
    use std::os::unix::fs::symlink;

    let directory = TempDir::new("session-save-confinement");
    let path = directory.write("main.rs", "one\n");
    let replacement = directory.write("replacement.rs", "replacement\n");
    let mut session = file_session(&directory.path);
    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "edited ");
    press_code(&mut session, KeyCode::Esc);
    std::fs::remove_file(&path).expect("the target can be replaced");
    symlink("replacement.rs", &path).expect("the temporary directory supports links");

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);

    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().to_string(), "edited one\n");
    assert_eq!(
        std::fs::read_to_string(replacement).expect("the replacement remains readable"),
        "replacement\n"
    );
    assert!(
        std::fs::symlink_metadata(path)
            .expect("the link remains")
            .file_type()
            .is_symlink()
    );
}

#[test]
fn a_failed_save_keeps_the_buffer_usable() {
    let directory = TempDir::new("session-failure");
    let mut session = file_session(&directory.path);

    // The path holds no file yet, so the open starts a new empty buffer. Its
    // directory is missing, so no write can succeed.
    session.open_path(directory.join("missing").join("main.rs"));
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "text");
    press_code(&mut session, KeyCode::Esc);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert!(session.buffer().is_modified());
    assert_eq!(session.buffer().to_string(), "text\n");
}

#[test]
fn write_quit_saves_the_buffer_and_then_ends_the_editor() {
    let directory = TempDir::new("session-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "two ");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        question(&session),
        "",
        "the save keeps every change, so `:wq` asks nothing"
    );
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "the editor waits for the save result"
    );
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "two one\n"
    );
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn write_quit_keeps_a_newer_edit_when_the_save_result_is_stale() {
    let directory = TempDir::new("session-stale-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "saved ");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    refuse_language_requests(&mut session);
    let request = session
        .take_file_request()
        .expect("write-quit queued one save request");
    let result = request.run();

    edit_behind_save(&mut session, |session| {
        press(session, 'o');
        type_keys(session, "newer");
        press_code(session, KeyCode::Esc);
    });
    let _ = session.apply_file_result(result);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the saved snapshot reached disk"),
        "saved one\n"
    );
    assert_eq!(session.buffer().to_string(), "saved one\nnewer\n");
    assert!(session.buffer().is_modified());
    assert_eq!(session.run_state(), RunState::Running);
    assert!(message(&session).ends_with(" 1L, 10B written"));

    let checkpoint = session
        .take_recovery_checkpoint()
        .expect("the newer edit remains queued after the stale save");
    assert_eq!(
        written(&checkpoint).baseline(),
        &RecoveryBaseline::saved("saved one\n"),
        "recovery compares against the exact stale snapshot that reached disk"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the newer save reached disk"),
        "saved one\nnewer\n"
    );
    assert!(!session.buffer().is_modified());
}

#[test]
fn an_indeterminate_save_keeps_dirty_state_and_queues_reconciliation() {
    let (directory, path, mut session) =
        opened_file("session-save-indeterminate", "main.rs", "one\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    refuse_language_requests(&mut session);
    let request = session.take_file_request().expect("the save was queued");
    let FileRequest::Save(request) = request else {
        panic!("the request is a save");
    };
    let report = kvim_workspace::Indeterminate::new(
        SaveError::Write(std::io::Error::other("metadata failed")),
        Vec::new(),
        vec![path.clone()],
    )
    .expect("the report stays inside its collection bounds");
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Indeterminate(report),
    });

    assert!(session.buffer().is_modified());
    assert!(
        matches!(
            session.take_workspace_request(),
            Some(kvim_workspace::WorkspaceRequest::ReadDirectory { .. })
        ),
        "tree reconciliation queued"
    );
    assert!(
        session.take_file_request().is_some(),
        "reload reconciliation queued"
    );
    let events = std::iter::from_fn(|| session.take_event()).collect::<Vec<_>>();
    assert!(events.iter().any(|published| matches!(
        published.event,
        crate::__private::EditorEvent::SaveReconciliationRequired { .. }
    )));
    assert!(!events.iter().any(|published| matches!(
        published.event,
        crate::__private::EditorEvent::FileWritten { .. }
    )));
    assert!(message(&session).contains("cannot prove save"));
    drop(directory);
}

#[test]
fn a_partly_written_file_names_the_copy_of_its_old_text() {
    let (directory, path, mut session) = opened_file("session-partial-save", "main.rs", "one\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    refuse_language_requests(&mut session);
    let Some(FileRequest::Save(request)) = session.take_file_request() else {
        panic!("the request is a save");
    };
    let requested = request.target.as_path().to_path_buf();
    let backup = directory.path.join("main.rs~");
    let report = kvim_workspace::Indeterminate::new(
        SaveError::Partial {
            backup: backup.clone(),
            source: std::io::Error::other("the disk is full"),
        },
        Vec::new(),
        vec![path],
    )
    .expect("the report stays inside its collection bounds");
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Indeterminate(report),
    });

    assert_eq!(
        message(&session),
        format!(
            "{} is only partly written; the old text is in {}",
            requested.display(),
            backup.display()
        )
    );
    assert!(session.buffer().is_modified());
}

#[test]
fn write_quit_keeps_an_undone_stale_save_dirty_and_open() {
    let directory = TempDir::new("session-undone-stale-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    refuse_language_requests(&mut session);
    let request = session
        .take_file_request()
        .expect("write-quit queued one save request");
    let result = request.run();
    let saved_revision = match &result {
        FileResult::Saved {
            outcome: DurableOutcome::Committed(saved),
            ..
        } => saved.revision,
        other => panic!("the save succeeds, got {other:?}"),
    };

    edit_behind_save(&mut session, |session| {
        press(session, 'i');
        type_keys(session, "y");
        press_code(session, KeyCode::Esc);
        press(session, 'u');
        press(session, 'u');
    });
    assert_eq!(session.buffer().to_string(), "one\n");
    assert!(
        !session.buffer().is_modified(),
        "the text history returned to its old saved position"
    );
    assert_ne!(session.buffer().revision(), saved_revision);

    let _ = session.apply_file_result(result);

    assert_eq!(
        std::fs::read_to_string(path).expect("the request snapshot reached disk"),
        "xone\n"
    );
    assert_eq!(session.buffer().to_string(), "one\n");
    assert!(session.active_buffer().is_modified());
    assert_eq!(session.run_state(), RunState::Running);
}

#[test]
fn space_x_unloads_a_clean_buffer_and_refuses_a_dirty_buffer() {
    let directory = TempDir::new("session-unload");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    let loaded = session.active();

    // Insert mode records one transaction for each key, so one undo reverses
    // one character.
    press(&mut session, 'i');
    type_keys(&mut session, "z");
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, " x");
    assert_eq!(session.active(), loaded, "a dirty buffer stays loaded");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );

    press(&mut session, 'u');
    assert!(!session.buffer().is_modified());
    type_keys(&mut session, " x");
    assert_ne!(session.active(), loaded);
    assert_eq!(session.buffers().len(), 1);
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(session.active()),
        "the window follows the unload"
    );
}

#[test]
fn space_x_closes_the_other_windows_that_show_the_buffer() {
    let directory = TempDir::new("session-unload-splits");
    let path = directory.write("first.rs", "one\n");
    directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);
    // The startup open replaces the construction scratch, so the second
    // buffer is the only one that can take over.
    let _ = session.open_initial(WorktreeRelativePath::new("second.rs").unwrap());
    run_file_request(&mut session);
    let second = session.active();
    let first = open_file(&mut session, path);
    assert_eq!(session.buffers().len(), 2);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.active(), first);

    type_keys(&mut session, " x");

    assert!(session.buffers().get(first).is_none(), "the buffer is gone");
    assert_eq!(
        session.windows().window_count(),
        1,
        "the other split closed"
    );
    assert_eq!(session.active(), second);
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(second),
        "the remaining window shows the second buffer"
    );
    assert_eq!(session.run_state(), RunState::Running);
}

#[test]
fn space_x_shows_the_most_recently_used_buffer_and_skips_unloaded_ones() {
    let directory = TempDir::new("session-unload-recent");
    let first_path = directory.write("a.rs", "a\n");
    let second_path = directory.write("b.rs", "b\n");
    let third_path = directory.write("c.rs", "c\n");
    let mut session = file_session(&directory.path);
    // The construction scratch stays loaded with the lowest identity, so the
    // old lowest-identity rule would pick it.
    let a = open_file(&mut session, first_path);
    let b = open_file(&mut session, second_path);
    let c = open_file(&mut session, third_path);
    let _ = session.switch_to(a);
    let _ = session.switch_to(c);
    let _ = session.switch_to(b);

    type_keys(&mut session, " x");
    assert_eq!(session.active(), c, "the previously used buffer follows");

    // The buffer before `c` was `b`, which is gone, so `a` follows now.
    type_keys(&mut session, " x");
    assert_eq!(session.active(), a, "an unloaded buffer is skipped");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(a)
    );
}

/// Opens one file into the session and returns the buffer that holds it.
pub(super) fn open_file(session: &mut Session, path: PathBuf) -> BufferId {
    session.open_path(path);
    run_file_request(session);
    session.active()
}

#[test]
fn the_close_keys_close_one_split_and_keep_the_buffer_loaded() {
    for close in [CloseKey::Leader, CloseKey::Control] {
        let directory = TempDir::new("session-close-split");
        let path = directory.write("first.rs", "one\n");
        let other = directory.write("second.rs", "two\n");
        let mut session = file_session(&directory.path);
        let _ = open_file(&mut session, other);
        // A second buffer stays loaded, so the buffer close would not end
        // the editor and would still remove the shown buffer.
        let buffer = open_file(&mut session, path);
        session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
        assert_eq!(session.windows().window_count(), 2);
        assert_eq!(session.active(), buffer);

        match close {
            CloseKey::Leader => {
                press(&mut session, ' ');
                press(&mut session, 'q');
            }
            CloseKey::Control => {
                press_ctrl(&mut session, 'q');
            }
        }

        assert_eq!(session.windows().window_count(), 1, "one window closed");
        assert_eq!(session.run_state(), RunState::Running);
        assert!(session.buffers().get(buffer).is_some(), "the buffer stays");
        assert_eq!(
            session.windows().buffer(session.windows().focused_window()),
            Some(buffer),
            "the remaining window still shows the buffer"
        );
    }
}

/// One key path that closes the focused window.
#[derive(Clone, Copy)]
enum CloseKey {
    Leader,
    Control,
}

#[test]
fn close_buffer_removes_one_of_several_buffers_and_moves_its_windows() {
    let directory = TempDir::new("session-close-buffer");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path);
    let second = open_file(&mut session, second_path);
    assert_eq!(session.active(), second);
    let loaded = session.buffers().len();

    let _ = session.apply_command(Command::CloseBuffer, None, None, NOW);
    assert!(
        session.buffers().get(second).is_none(),
        "the closed buffer left the list"
    );
    assert_eq!(
        session.buffers().len(),
        loaded - 1,
        "no buffer took its place"
    );
    assert_ne!(session.active(), second, "the close falls back to another");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(session.active()),
        "every window follows the close"
    );
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "another buffer stays loaded, so the editor keeps running"
    );
}

#[test]
fn close_buffer_ends_the_editor_on_the_last_buffer_and_unload_keeps_it_open() {
    let directory = TempDir::new("session-close-last-buffer");

    // A fresh session holds its scratch buffer alone, so both commands act on
    // the last loaded buffer here.
    let mut unloading = file_session(&directory.path);
    assert_eq!(unloading.buffers().len(), 1);
    let scratch = unloading.active();
    let _ = unloading.apply_command(Command::UnloadBuffer, None, None, NOW);
    assert_ne!(
        unloading.active(),
        scratch,
        "a new scratch buffer took over"
    );
    assert_eq!(unloading.buffers().len(), 1);
    assert_eq!(
        unloading.run_state(),
        RunState::Running,
        "an unload never ends the editor"
    );

    // Closing the last buffer ends the editor, as Neovim's `:q` does.
    let mut closing = file_session(&directory.path);
    assert_eq!(closing.buffers().len(), 1);
    let _ = closing.apply_command(Command::CloseBuffer, None, None, NOW);
    assert_eq!(closing.run_state(), RunState::Finished);
}

#[test]
fn close_buffer_refuses_a_modified_buffer_while_another_stays_loaded() {
    let directory = TempDir::new("session-close-dirty-buffer");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _ = open_file(&mut session, first_path);
    let second = open_file(&mut session, second_path);

    press(&mut session, 'i');
    type_keys(&mut session, "z");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());

    let _ = session.apply_command(Command::CloseBuffer, None, None, NOW);
    assert_eq!(session.active(), second, "a dirty buffer stays loaded");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
}

#[test]
fn save_and_close_writes_the_file_then_closes_one_split_and_keeps_the_buffer() {
    let directory = TempDir::new("session-save-and-close");
    let path = directory.write("first.rs", "one\n");
    let mut session = file_session(&directory.path);
    let _ = open_file(&mut session, directory.write("second.rs", "two\n"));
    let buffer = open_file(&mut session, path.clone());

    // A second window shows the same buffer. The second loaded buffer keeps
    // the buffer close from ending the editor.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    modify_active_buffer(&mut session);

    press(&mut session, ' ');
    press(&mut session, 'w');
    press(&mut session, 'q');
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "zone\n",
        "the save reached the file before the close"
    );
    assert_eq!(session.windows().window_count(), 1, "one window closed");
    assert_eq!(session.run_state(), RunState::Running);
    assert!(session.buffers().get(buffer).is_some(), "the buffer stays");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(buffer),
        "the remaining window still shows the buffer"
    );
    assert!(!session.active_buffer().is_modified());
}

/// Modifies the active buffer with one inserted character.
fn modify_active_buffer(session: &mut Session) {
    press(session, 'i');
    type_keys(session, "z");
    press_code(session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());
}

#[test]
fn save_all_buffers_writes_every_modified_buffer_from_one_command() {
    let directory = TempDir::new("session-save-all");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path.clone());
    modify_active_buffer(&mut session);
    let second = open_file(&mut session, second_path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    // The editor runs one file operation at a time, so the run queues one save
    // for each buffer, one after the other.
    run_file_request(&mut session);
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&first_path).expect("the first file exists"),
        "zone\n",
        "the run wrote the buffer that was not active"
    );
    assert_eq!(
        std::fs::read_to_string(&second_path).expect("the second file exists"),
        "ztwo\n"
    );
    assert_eq!(session.active(), second, "the run changed no active buffer");
    assert_eq!(message(&session), "2 buffers written");
    assert!(
        session.take_file_request().is_none(),
        "the complete run queues no further save"
    );
}

#[test]
fn save_all_buffers_never_writes_the_scratch_buffer() {
    let directory = TempDir::new("session-save-all-scratch");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    // A fresh session holds one scratch buffer, which no file backs.
    let scratch = session.active();
    modify_active_buffer(&mut session);
    let _loaded = open_file(&mut session, path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "zone\n"
    );
    assert_eq!(
        message(&session),
        "1 buffer written; 1 buffer holds no file name"
    );
    assert!(
        session
            .buffers()
            .get(scratch)
            .expect("the scratch buffer stays loaded")
            .is_modified(),
        "the scratch buffer holds no file name, so no save reached it"
    );
    assert!(
        session.take_file_request().is_none(),
        "the scratch buffer never blocks the run"
    );
}

#[test]
fn save_all_buffers_reports_no_modified_buffer_and_starts_no_file_operation() {
    let directory = TempDir::new("session-save-all-clean");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    let _loaded = open_file(&mut session, path);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);

    assert_eq!(message(&session), "no modified buffer to save");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Info)
    );
    assert!(
        session.take_file_request().is_none(),
        "a run without a buffer starts no file operation"
    );
}

#[test]
fn save_all_buffers_goes_on_past_a_failed_save() {
    let directory = TempDir::new("session-save-all-failure");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path.clone());
    modify_active_buffer(&mut session);
    let _second = open_file(&mut session, second_path.clone());
    modify_active_buffer(&mut session);

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    let request = session
        .take_file_request()
        .expect("the run queued one save");
    let FileRequest::Save(request) = request else {
        panic!("the request is a save");
    };
    let _ = session.apply_file_result(FileResult::Saved {
        buffer: request.buffer,
        requested: request.target.as_path().to_path_buf(),
        target: Some(request.target),
        outcome: DurableOutcome::Unchanged(SaveError::ReadOnly),
    });

    run_file_request(&mut session);

    assert_eq!(
        message(&session),
        format!(
            "1 buffer written; cannot save {}: the file is read-only; use :w! to write it",
            first_path.display()
        )
    );
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert_eq!(
        std::fs::read_to_string(&second_path).expect("the second file exists"),
        "ztwo\n",
        "the run wrote the later buffer"
    );
}

/// Reports one workspace change, like the coalesced burst of the watcher.
///
/// A content change names no path at all, so one burst asks the session to
/// check every loaded buffer against its file.
///
/// `root` is the worktree root of the session under test. The session drops a
/// burst of another root, so a burst that names the working directory of the
/// test process would reach no buffer of a session over a temporary directory.
pub(super) fn report_watch_change(session: &mut Session, root: &Path) -> Redraw {
    let watched = test_root(root.to_path_buf());
    let mut batch = WatchBatch::default();
    batch.push(
        &WatchEvent::new(watched, root.join("changed"), WatchKind::Modified)
            .expect("the event lies below the session root"),
    );
    session.apply_watch_batch(&batch)
}

/// Runs the reload check that one workspace change queued.
fn run_watch_reload(session: &mut Session, root: &Path) {
    let _ = report_watch_change(session, root);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let _ = session.apply_file_result(request.run());
}

/// Returns the external-change marker of the active buffer.
fn external(session: &Session) -> Option<ExternalChange> {
    session.active_buffer().external_change()
}

/// Opens one file in a session that has no state directory.
fn opened_file(label: &str, name: &str, text: &str) -> (TempDir, PathBuf, Session) {
    let directory = TempDir::new(label);
    let path = directory.write(name, text);
    let mut session = file_session(&directory.path);
    session.open_path(path.clone());
    run_file_request(&mut session);
    (directory, path, session)
}

#[test]
fn status_summarizes_diagnostics_by_semantic_severity() {
    let diagnostic = |severity| Diagnostic {
        span: SourceSpan::new(DocumentPosition::new(0, 0), DocumentPosition::new(0, 1)),
        severity,
        message: "status test".to_owned(),
        source: "test".to_owned(),
    };
    let diagnostics = [
        diagnostic(DiagnosticSeverity::Error),
        diagnostic(DiagnosticSeverity::Warning),
        diagnostic(DiagnosticSeverity::Information),
        diagnostic(DiagnosticSeverity::Hint),
        diagnostic(DiagnosticSeverity::Error),
    ];

    assert_eq!(
        super::diagnostic_summary(&diagnostics),
        super::EditorDiagnosticSummary {
            errors: 2,
            warnings: 1,
            information: 1,
            hints: 1,
        }
    );
}

#[test]
fn a_dirty_buffer_never_reloads_and_reports_the_external_change_once() {
    let (directory, path, mut session) = opened_file("session-reload-dirty", "main.rs", "one\n");

    press(&mut session, 'i');
    type_keys(&mut session, "edited ");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.buffer().is_modified());

    std::fs::write(&path, "another program wrote a much longer line\n")
        .expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(
        session.buffer().to_string(),
        "edited one\n",
        "a buffer with unsaved changes never reloads"
    );
    assert!(session.buffer().is_modified());
    assert_eq!(external(&session), Some(ExternalChange::Changed));
    assert_eq!(
        message(&session),
        "main.rs changed on disk; the buffer keeps its unsaved changes"
    );

    // The editor reports one external change once, so a workspace that changes
    // often never fills the message line.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(message(&session), "");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(message(&session), "");
    assert_eq!(session.buffer().to_string(), "edited one\n");
}

#[test]
fn a_clean_buffer_reloads_after_an_external_change() {
    let (directory, path, mut session) = opened_file("session-reload-clean", "main.rs", "one\n");

    // A file that keeps its length reports no change, so the test changes it.
    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(message(&session), "", "the open message is cleared");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
    assert!(!session.buffer().is_modified());
    assert_eq!(
        session
            .status()
            .path
            .and_then(|path| path.as_path().file_name()),
        Some(std::ffi::OsStr::new("main.rs")),
    );
    assert!(!session.status().modified);
    assert_eq!(external(&session), None);
    assert_eq!(message(&session), "", "a background reload reports nothing");

    // The reload recorded the new file state, so the next save is no conflict.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert!(!session.buffer().is_modified());
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "one\ntwo\n"
    );
}

#[test]
fn a_dormant_presentation_clears_when_its_file_reloads_outside_its_range() {
    let directory = TempDir::new("source-presentation-dormant-reload");
    let first = directory.write("first.rs", "one\ntwo\nthree\n");
    let second = directory.write("second.rs", "other\n");
    let mut session = file_session(&directory.path);
    session.open_path(first.clone());
    run_file_request(&mut session);
    session.install_source_presentation(SourcePresentation::new(
        WorktreeRelativePath::new("first.rs").expect("the test path is relative"),
        vec![SourceAnnotation::new(2, 2, "last".to_owned())],
    ));
    session.open_path(second);
    run_file_request(&mut session);
    assert!(session.source_presentation().is_some());

    std::fs::write(&first, "one\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert!(session.source_presentation().is_none());
}

#[test]
fn a_buffer_that_no_window_shows_reloads_in_the_background() {
    let directory = TempDir::new("session-reload-background");
    let first = directory.write("first.rs", "first\n");
    let second = directory.write("second.rs", "second\n");
    let mut session = file_session(&directory.path);

    session.open_path(second.clone());
    run_file_request(&mut session);
    let background = session.active();
    session.open_path(first);
    run_file_request(&mut session);
    assert_ne!(session.active(), background);

    std::fs::write(&second, "second, and changed\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    let reloaded = session
        .buffers()
        .get(background)
        .expect("the background buffer stays loaded");
    assert_eq!(reloaded.text().to_string(), "second, and changed\n");
    assert!(!reloaded.text().is_modified());
}

#[test]
fn a_reload_keeps_the_cursor_and_clamps_it_into_a_shorter_file() {
    let (directory, path, mut session) = opened_file(
        "session-reload-cursor",
        "main.rs",
        "one\ntwo\nthree\nfour\nfive\n",
    );

    type_keys(&mut session, "jj");
    assert_eq!(session.cursor().line().get(), 2);

    // A file that keeps the cursor line keeps the cursor.
    std::fs::write(&path, "one\ntwo\nthree, longer\nfour\nfive\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.cursor().line().get(), 2);

    // A file that became shorter clamps the cursor and the viewport.
    std::fs::write(&path, "one\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.buffer().to_string(), "one\n");
    assert_eq!(session.cursor().line().get(), 0);
    assert_eq!(
        session
            .windows()
            .state(session.windows().focused_window())
            .expect("the focused window is a leaf")
            .first_line(),
        0
    );
}

#[test]
fn a_deleted_file_keeps_its_buffer_editable_and_reports_it() {
    let (directory, path, mut session) = opened_file("session-reload-deleted", "main.rs", "one\n");

    std::fs::remove_file(&path).expect("the file exists");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(
        session.buffer().to_string(),
        "one\n",
        "the buffer holds the only remaining copy"
    );
    assert_eq!(external(&session), Some(ExternalChange::Missing));
    assert_eq!(
        message(&session),
        "main.rs is gone from disk; the buffer keeps the only copy"
    );

    // The buffer stays editable, and a save writes the file again.
    press(&mut session, 'i');
    type_keys(&mut session, "kept ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "kept one\n");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    run_file_request(&mut session);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the save wrote the file again"),
        "kept one\n"
    );
    assert_eq!(external(&session), None, "the save cleared the marker");
}

#[test]
fn a_renamed_file_reaches_the_same_missing_state() {
    let (directory, path, mut session) = opened_file("session-reload-renamed", "main.rs", "one\n");

    std::fs::rename(&path, directory.join("other.rs")).expect("the file exists");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(session.buffer().to_string(), "one\n");
    assert_eq!(external(&session), Some(ExternalChange::Missing));
    assert!(!session.buffer().is_modified());
}

#[test]
fn a_reload_reaches_the_language_server_with_the_reloaded_text() {
    let (directory, path, mut session) =
        opened_file("session-reload-language", "main.rs", "fn main() {}\n");

    std::fs::write(&path, "fn main() { println!(); }\n").expect("the file is writable");
    let _ = report_watch_change(&mut session, &directory.path);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    refuse_language_requests(&mut session);
    let _ = session.apply_file_result(request.run());

    let synchronization = session
        .take_language_request()
        .expect("the reload synchronizes the document");
    match synchronization {
        LanguageRequest::Open { revision, text, .. } => {
            assert_eq!(&*text, "fn main() { println!(); }\n");
            assert_eq!(
                revision,
                session.buffer().revision(),
                "the server copy carries the revision of the reloaded text"
            );
        }
        other => panic!("a reload opens the document again, not {other:?}"),
    }
}

#[test]
fn a_generation_zero_analysis_is_rejected_after_reload_to_generation_one() {
    let (directory, path, mut session) = opened_file(
        "session-reload-analysis-generation",
        "main.rs",
        "fn old() {}\n",
    );
    let buffer = session.active();
    let bytes_max = session.buffer().bytes_max();
    let old = session
        .take_analysis_request()
        .expect("the generation-zero text needs analysis");

    std::fs::write(&path, "fn new() {}\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(
        session.active(),
        buffer,
        "reload keeps the stable buffer identity"
    );
    assert_eq!(session.buffer().revision().generation().get(), 1);
    assert_eq!(session.buffer().version().get(), 0);
    assert_eq!(session.buffer().bytes_max(), bytes_max);

    let cancellation = CancellationToken::new();
    assert_eq!(
        session.apply_analysis_result(old.run(&cancellation)),
        Redraw::Skipped,
        "a generation-zero result cannot publish into generation one"
    );
}

#[test]
fn an_obsolete_reload_result_never_replaces_the_buffer() {
    let (directory, path, mut session) = opened_file("session-reload-obsolete", "main.rs", "one\n");

    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
    let _ = report_watch_change(&mut session, &directory.path);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let result = request.run();

    // The user edits the buffer while the check runs, so its outcome describes
    // a buffer state that the editor already left.
    press(&mut session, 'i');
    type_keys(&mut session, "typed ");
    press_code(&mut session, KeyCode::Esc);
    let _ = session.apply_file_result(result);

    assert_eq!(session.buffer().to_string(), "typed one\n");
    assert!(session.buffer().is_modified());
}

#[test]
fn a_reload_result_for_a_moved_target_is_obsolete() {
    let (directory, path, mut session) = opened_file("session-reload-moved", "main.rs", "one\n");
    let buffer = session.active();

    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
    let _ = report_watch_change(&mut session, &directory.path);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let result = request.run();

    let moved = directory.join("moved.rs");
    std::fs::rename(path, &moved).expect("the file can move inside the worktree");
    let _ = session.apply_workspace_result(WorkspaceResult::Mutated {
        outcome: DurableOutcome::Committed(MutationOutcome {
            replaced: Vec::new(),
            updates: vec![BufferPathUpdate {
                buffer,
                path: moved.clone(),
            }],
            changed: Vec::new(),
            selection: None,
            moved: Vec::new(),
        }),
    });
    let _ = session.apply_file_result(result);

    assert_eq!(session.active_buffer().path(), Some(moved.as_path()));
    assert_eq!(session.buffer().to_string(), "one\n");
    assert_eq!(external(&session), None);
}

#[test]
fn a_file_that_grew_past_the_size_limit_keeps_its_buffer() {
    let directory = TempDir::new("session-reload-limit");
    let path = directory.write("main.rs", "one\n");
    let mut settings = EditorSettings::default();
    settings.files.max_file_bytes = 8;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );

    session.open_path(path.clone());
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "one\n");

    std::fs::write(&path, "far above the limit\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(session.buffer().to_string(), "one\n");
    assert_eq!(external(&session), Some(ExternalChange::Changed));
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
}

#[test]
fn the_edit_command_reloads_a_clean_buffer_and_asks_before_a_dirty_one() {
    let (_directory, path, mut session) = opened_file("session-reload-command", "main.rs", "one\n");

    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Info)
    );

    // A buffer with unsaved changes asks before the file replaces its text.
    press(&mut session, 'i');
    type_keys(&mut session, "typed ");
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    assert!(
        session.take_file_request().is_none(),
        "the open question reads no file"
    );
    assert_eq!(
        question(&session),
        "Reload main.rs and discard the unsaved changes",
        "the question names the buffer"
    );
    assert_eq!(session.buffer().to_string(), "typed one\ntwo\n");

    // The direct `y` choice answers and starts the reload immediately.
    press(&mut session, 'y');
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
    assert!(!session.buffer().is_modified());
}

#[test]
fn a_cancelled_reload_keeps_the_buffer_and_its_unsaved_text() {
    // Legacy helper inputs map to the safe negative choice before this
    // call.
    for value in ["n", "", "no", "ya"] {
        let (_directory, path, mut session) =
            opened_file("session-reload-cancel", "main.rs", "one\n");
        std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
        press(&mut session, 'i');
        type_keys(&mut session, "typed ");
        press_code(&mut session, KeyCode::Esc);

        press(&mut session, ':');
        type_keys(&mut session, "e");
        press_code(&mut session, KeyCode::Enter);
        answer(&mut session, value);

        assert!(
            session.take_file_request().is_none(),
            "{value:?} reads no file"
        );
        assert_eq!(
            session.buffer().to_string(),
            "typed one\n",
            "{value:?} keeps the unsaved text"
        );
        assert!(
            session.buffer().is_modified(),
            "{value:?} keeps the changes"
        );
        assert_eq!(question(&session), "", "{value:?} closes the question");
        assert_eq!(message(&session), "", "{value:?} leaves no trace");
    }
}

#[test]
fn a_confirmed_reload_reads_the_file_of_the_buffer_that_the_question_named() {
    let (directory, path, mut session) = opened_file("session-reload-moved", "main.rs", "one\n");
    press(&mut session, 'i');
    type_keys(&mut session, "typed ");
    press_code(&mut session, KeyCode::Esc);
    let asked = session.active();
    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");

    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        question(&session),
        "Reload main.rs and discard the unsaved changes"
    );

    // One open completes while the question waits, so another buffer becomes
    // active. The answer still reads the file of the named buffer.
    session.open_path(directory.write("other.rs", "other\n"));
    run_file_request(&mut session);
    assert_ne!(session.active(), asked, "the open moved the focus");

    answer(&mut session, "y");
    run_file_request(&mut session);

    let reloaded = session
        .buffers()
        .get(asked)
        .expect("the named buffer stays loaded");
    assert_eq!(reloaded.text().to_string(), "one\ntwo\n");
    assert!(!reloaded.is_modified());
    assert_eq!(
        session.buffer().to_string(),
        "other\n",
        "the reload replaced no other buffer"
    );
}

#[test]
fn the_forced_edit_command_discards_the_unsaved_changes_and_reloads() {
    let (_directory, path, mut session) = opened_file("session-reload-forced", "main.rs", "one\n");

    press(&mut session, 'i');
    type_keys(&mut session, "typed ");
    press_code(&mut session, KeyCode::Esc);
    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");

    press(&mut session, ':');
    type_keys(&mut session, "e!");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(question(&session), "", "`:e!` asks nothing");
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
    assert!(!session.buffer().is_modified());
    assert_eq!(external(&session), None);
}

/// Returns the highlight spans that the frame reads for the active buffer.
fn highlights(session: &Session) -> usize {
    session.visible().highlights(session.active()).len()
}

/// Opens one file in a session that has no state directory.
fn opened(name: &str, text: &str) -> (TempDir, Session) {
    let directory = TempDir::new("session-language");
    let path = directory.write(name, text);
    let mut session = file_session(&directory.path);
    session.open_path(path);
    run_file_request(&mut session);
    (directory, session)
}

/// Runs the queued analysis job, like the event loop and the worker service.
fn run_analysis(session: &mut Session) -> Redraw {
    let request = session
        .take_analysis_request()
        .expect("the buffer needs one analysis");
    let result = request.run(&CancellationToken::new());
    session.apply_analysis_result(result)
}

#[test]
fn an_accepted_analysis_reaches_the_view_and_an_obsolete_one_is_rejected() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
    assert_eq!(highlights(&session), 0, "no result is accepted yet");

    let request = session
        .take_analysis_request()
        .expect("a Rust buffer needs one analysis");
    assert_eq!(request.buffer(), Some(session.active()));
    assert!(
        session.take_analysis_request().is_none(),
        "one analysis runs at a time"
    );
    let obsolete = request.run(&CancellationToken::new());

    // One edit moves the buffer past the version that the job read.
    press(&mut session, 'o');
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.apply_analysis_result(obsolete),
        Redraw::Skipped,
        "an obsolete buffer version changes nothing"
    );
    assert_eq!(
        highlights(&session),
        0,
        "an obsolete result enters no cache"
    );

    // The next job reads the current version, so its spans reach the view.
    assert_eq!(run_analysis(&mut session), Redraw::Needed);
    assert!(highlights(&session) > 0);
    assert!(
        session.take_analysis_request().is_none(),
        "the accepted result already describes the current version"
    );
}

#[test]
fn a_burst_of_obsolete_analyses_costs_one_log_entry_and_keeps_an_earlier_report() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");

    // One report reaches the message line before the burst starts.
    press(&mut session, ':');
    type_keys(&mut session, "nosuchcommand");
    press_code(&mut session, KeyCode::Enter);
    let earlier = message(&session);
    assert!(!earlier.is_empty(), "the command line rejected the command");

    // The user types while every analysis runs, so every result is obsolete.
    let burst = LOG_ENTRIES_MAX + 16;
    for _ in 0..burst {
        let request = session
            .take_analysis_request()
            .expect("the changed buffer needs one analysis");
        let obsolete = request.run(&CancellationToken::new());
        press(&mut session, 'o');
        press_code(&mut session, KeyCode::Esc);
        assert_eq!(
            session.apply_analysis_result(obsolete),
            Redraw::Skipped,
            "an obsolete buffer version changes nothing"
        );
    }

    let rows = open_log(&mut session, "logs");
    let jobs: Vec<&String> = rows.iter().filter(|row| row.contains(" JOB ")).collect();
    assert_eq!(
        jobs.len(),
        1,
        "the whole burst costs one entry, but the log holds {jobs:?}"
    );
    assert!(
        jobs[0].ends_with(&format!("analysis rejected: the buffer changed (x{burst})")),
        "the entry names its job, its outcome, and its count, not {:?}",
        jobs[0]
    );
    assert!(
        rows.iter().any(|row| row.ends_with(&earlier)),
        "the report from before the burst is still in {rows:?}"
    );
}

#[test]
fn a_buffer_without_an_adapter_needs_no_analysis_and_stays_editable() {
    let (_directory, mut session) = opened("notes.txt", "plain text\n");
    assert!(session.take_analysis_request().is_none());
    assert_eq!(highlights(&session), 0);

    press(&mut session, 'i');
    type_keys(&mut session, "more ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "more plain text\n");
}

#[test]
fn space_slash_toggles_the_line_comment_of_the_language_adapter() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
    type_keys(&mut session, " /");
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");

    // The toggle is one transaction, so one undo reverses it.
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "fn main() {}\n");

    // A Visual Line selection toggles every selected line.
    let (_directory, mut session) = opened("pair.rs", "let a = 1;\nlet b = 2;\n");
    type_keys(&mut session, "Vj /");
    assert_eq!(
        session.buffer().to_string(),
        "// let a = 1;\n// let b = 2;\n"
    );
}

#[test]
fn a_comment_toggle_without_an_adapter_changes_nothing_and_reports_why() {
    let (_directory, mut session) = opened("notes.txt", "plain text\n");
    type_keys(&mut session, " /");
    assert_eq!(session.buffer().to_string(), "plain text\n");
    assert_eq!(
        message(&session),
        "no language adapter provides a line-comment token for this buffer"
    );
}

#[test]
fn the_syntax_indent_opens_a_line_one_level_deeper_inside_a_block() {
    let (_directory, mut session) = opened("block.rs", "fn main() {\n}\n");

    // Without a parse result the previous-line rule keeps column zero.
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "fn main() {\nx\n}\n");
    press(&mut session, 'u');
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "fn main() {\n}\n");

    // With the accepted analysis the new line follows the syntax tree.
    run_analysis(&mut session);
    type_keys(&mut session, "gg");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "fn main() {\n    x\n}\n");

    // `Enter` reads the same rule, and a closing delimiter loses one level.
    run_analysis(&mut session);
    type_keys(&mut session, "A");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "y");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "fn main() {\n    x\n    y\n}\n"
    );
}

/// One attribute set inside another, so one level and two levels both appear.
///
/// The text names no `let`, so every level follows from the attribute sets
/// alone.
const NESTED_ATTRIBUTE_SETS: &str = "{\n  a = {\n    b = 1;\n  };\n}\n";

#[test]
fn the_language_adapter_declares_the_width_of_one_indent_level() {
    // Nix indents with two columns, while the settings tab width is four.
    let (_directory, mut session) = opened("one.nix", NESTED_ATTRIBUTE_SETS);
    run_analysis(&mut session);
    type_keys(&mut session, "gg");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "{\n  x\n  a = {\n    b = 1;\n  };\n}\n"
    );

    // Two levels take twice the width of the language.
    let (_directory, mut session) = opened("two.nix", NESTED_ATTRIBUTE_SETS);
    run_analysis(&mut session);
    type_keys(&mut session, "ggj");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "{\n  a = {\n    x\n    b = 1;\n  };\n}\n"
    );
}

/// One reported module, trimmed to the smallest shape that carries a `let`, an
/// `in` body, and one nested attribute set.
const NIX_LET_MODULE: &str = concat!(
    "{ config, pkgs, ... }:\n",
    "\n",
    "let\n",
    "  guard = 1;\n",
    "in\n",
    "{\n",
    "  xdg.configFile.\"keel\" = {\n",
    "    recursive = true;\n",
    "  };\n",
    "}\n",
);

#[test]
fn a_new_line_after_the_last_binding_of_a_nix_let_body_takes_one_level() {
    let (_directory, mut session) = opened("home.nix", NIX_LET_MODULE);
    run_analysis(&mut session);

    // `G` reaches the closing brace of the file, and `k` reaches the `};` that
    // closes the last attribute set. The `let` spans that body, so counting the
    // level of the `let` as well would open the new line eight columns deep.
    type_keys(&mut session, "G");
    press(&mut session, 'k');
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);

    assert_eq!(
        session.buffer().to_string(),
        concat!(
            "{ config, pkgs, ... }:\n",
            "\n",
            "let\n",
            "  guard = 1;\n",
            "in\n",
            "{\n",
            "  xdg.configFile.\"keel\" = {\n",
            "    recursive = true;\n",
            "  };\n",
            "  x\n",
            "}\n",
        )
    );
}

#[test]
fn the_tab_key_takes_the_width_of_the_language_or_of_the_settings() {
    // Nix indents with two columns, while the settings tab width is four.
    let (_directory, mut session) = opened("tab.nix", "a = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "  a = 1;\n");

    // Rust indents with four columns.
    let (_directory, mut session) = opened("tab.rs", "let x = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "    let x = 1;\n");

    // A buffer that no adapter serves keeps the settings width.
    let (_directory, mut session) = opened("tab.txt", "a = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "    a = 1;\n");

    // A language declares a column count, never a tab character, so a session
    // that keeps hard tabs inserts one tab in every language.
    let directory = TempDir::new("session-hard-tab");
    let path = directory.write("tab.nix", "a = 1;\n");
    let mut settings = EditorSettings::default();
    settings.indent.expand_tab = false;
    let mut hard = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    hard.open_path(path);
    run_file_request(&mut hard);
    press(&mut hard, 'i');
    press_code(&mut hard, KeyCode::Tab);
    assert_eq!(hard.buffer().to_string(), "\ta = 1;\n");
}

#[test]
fn one_shift_step_takes_the_width_of_the_language_or_of_the_settings() {
    // The width of one level is also the step of `>` and `<`, as it is in Vim.
    let (_directory, mut session) = opened("shift.nix", "a = 1;\n");
    type_keys(&mut session, "V>");
    assert_eq!(session.buffer().to_string(), "  a = 1;\n");
    type_keys(&mut session, "<");
    assert_eq!(session.buffer().to_string(), "a = 1;\n");

    // A buffer that no adapter serves keeps the settings width.
    let (_directory, mut session) = opened("shift.txt", "a = 1;\n");
    type_keys(&mut session, "V>");
    assert_eq!(session.buffer().to_string(), "    a = 1;\n");
}

#[test]
fn every_window_paints_its_own_buffer_and_only_the_focused_one_holds_the_cursor() {
    let directory = TempDir::new("session-splits");
    let first = directory.write("first.rs", "fn first() {}\n");
    let second = directory.write("second.rs", "fn second() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(first);
    run_file_request(&mut session);
    let left = session.windows().focused_window();
    let left_buffer = session.active();

    // `Ctrl-Enter` splits with the adaptive rule and focuses the new window.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    assert_ne!(left, right);

    session.open_path(second);
    run_file_request(&mut session);
    let right_buffer = session.active();
    assert_ne!(left_buffer, right_buffer);
    assert_eq!(session.windows().buffer(left), Some(left_buffer));
    assert_eq!(session.windows().buffer(right), Some(right_buffer));

    // The focus moves back, and the editing state follows the focused window.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(
        session.active(),
        left_buffer,
        "a key must change the buffer that the focused window shows"
    );
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn first() {}\n");
}

#[test]
fn an_unsupported_target_is_rejected_and_leaves_the_editor_usable() {
    let directory = TempDir::new("session-reject");
    let mut session = file_session(&directory.path);

    // The target is a directory below the root, because the root itself names
    // no worktree-relative path and the transition rejects it before the read.
    session.open_path(directory.dir("nested"));
    run_file_request(&mut session);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert_eq!(session.buffers().len(), 1, "no buffer holds a directory");

    press(&mut session, 'i');
    type_keys(&mut session, "text");
    assert_eq!(session.buffer().to_string(), "text\n");
}

#[test]
fn a_server_that_the_workspace_does_not_use_is_reported_once_and_editing_continues() {
    let directory = TempDir::new("session-unused-server");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    // The load queues one open. This workspace uses no declared server of the
    // buffer, which is a normal state and not a failure.
    refuse_language_requests_with(&mut session, || LspError::UnusedInWorkspace);
    assert_eq!(
        message(&session),
        "this workspace uses no language server for this buffer; editing continues",
        "an unused server names its own state, not a missing installation"
    );

    // The state reaches the message line once, so a later question repeats it
    // never.
    type_keys(&mut session, " k");
    refuse_language_requests_with(&mut session, || LspError::UnusedInWorkspace);
    assert_eq!(message(&session), "");

    // The editor stays fully usable without the server.
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");
}

#[test]
fn a_missing_language_server_is_reported_once_and_editing_continues() {
    let directory = TempDir::new("session-missing-server");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    // The load queues one open, which reaches no server on this system.
    refuse_language_requests(&mut session);
    assert_eq!(
        message(&session),
        "no language server serves this buffer",
        "a missing server is a normal state, not a failure"
    );

    // Every later question finds the state already reported. `Space e` reads
    // the published diagnostics instead, so it asks no server at all.
    for keys in [" k", "gd"] {
        type_keys(&mut session, keys);
        refuse_language_requests(&mut session);
        assert_eq!(
            message(&session),
            "",
            "`{keys}` must not repeat the report of a missing server"
        );
    }

    // The editor stays fully usable without a language server.
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");
}

#[test]
fn a_refusal_opens_no_document_again_without_a_lost_copy() {
    let directory = TempDir::new("session-refused-request");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    refuse_language_requests(&mut session);

    // The edit queues one incremental change of the document.
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    let change = session
        .take_language_request()
        .expect("the edit queued one synchronization");
    assert_eq!(change.kind(), LanguageRequestKind::Synchronization);

    // No running session took the change, so no copy of that document exists
    // and no fresh open can repair one.
    let _ = session.apply_language_dispatch(&change, Err(LspError::NoServerDeclared));
    assert!(
        session.take_language_request().is_none(),
        "a refusal that names no running session opens no document again"
    );

    // A question carries no text, so its refusal leaves no copy behind. The
    // editor releases the question and opens no document again.
    type_keys(&mut session, "gd");
    let query = session
        .take_language_request()
        .expect("the keys asked one question");
    assert_eq!(query.kind(), LanguageRequestKind::Query);
    let _ = session.apply_language_dispatch(&query, Err(LspError::Saturated));
    assert!(
        session.take_language_request().is_none(),
        "a refused question opens no document again"
    );

    // The editor stays fully usable after both refusals.
    press(&mut session, 'i');
    type_keys(&mut session, "y");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "yxfn main() {}\n");
}

#[test]
fn the_format_on_save_toggle_changes_the_active_buffer_alone() {
    let directory = TempDir::new("session-format-toggle");
    let first = directory.write("first.rs", "one\n");
    let second = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    session.open_path(first.clone());
    run_file_request(&mut session);
    session.open_path(second);
    run_file_request(&mut session);

    assert_eq!(
        session.status().formatter,
        super::EditorFormatterStatus::AvailableEnabled
    );

    // Every new buffer follows the settings default, so its save formats first.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "format-on-save asks the language server before the write"
    );
    run_file_request(&mut session);

    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is off for this buffer");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "the toggled buffer saves its content as it is"
    );
    run_file_request(&mut session);

    // The toggle is per buffer, so no other buffer and no default changed. The
    // first file is loaded already, so its path reaches its buffer without a
    // new read.
    session.open_path(first);
    assert!(session.take_file_request().is_none());
    assert_eq!(session.active_buffer().name(), "first.rs");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "the toggle of one buffer never changes another buffer"
    );
    run_file_request(&mut session);

    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is off for this buffer");
    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is on for this buffer");
}

#[test]
fn a_save_starts_no_format_that_no_formatter_can_answer() {
    let directory = TempDir::new("session-format-absent");
    let plain = directory.write("notes.txt", "plain\n");
    let code = directory.write("code.rs", "fn code() {}\n");
    let mut session = file_session(&directory.path);

    // The scratch buffer holds no file name, so no adapter serves it and its
    // save asks nothing.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "a buffer without a file name starts no format query"
    );

    session.open_path(plain);
    run_file_request(&mut session);

    // No adapter owns the plain-text path, so no formatter can answer a
    // question about it.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "a buffer that no formatter serves starts no format query"
    );
    run_file_request(&mut session);
    assert!(
        message(&session).ends_with("written"),
        "the save reports its own result alone, and got {}",
        message(&session)
    );

    // The save changed no remembered state, so the toggle still reports the
    // missing formatter instead of a state.
    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "no formatter serves this buffer");

    // A buffer that one formatter serves keeps the question of its save.
    session.open_path(code);
    run_file_request(&mut session);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "a buffer that one formatter serves still formats before its save"
    );
    run_file_request(&mut session);
}

/// Returns the first visible line of one window.
fn first_line(session: &Session, window: WindowId) -> usize {
    session
        .windows()
        .state(window)
        .expect("the window exists")
        .first_line()
}

/// Returns the cursor line of one window.
fn cursor_line(session: &Session, window: WindowId) -> usize {
    session
        .windows()
        .state(window)
        .expect("the window exists")
        .cursor()
        .line()
        .get()
}

/// Creates a session with one long buffer and one vertical split.
///
/// The function returns the left window and the right window, and the right
/// window holds the focus, as a new split always does.
fn split_session(lines: usize) -> (Session, WindowId, WindowId) {
    let mut session = session(80, 24);
    press(&mut session, 'i');
    for index in 0..lines {
        if index > 0 {
            press_code(&mut session, KeyCode::Enter);
        }
        type_keys(&mut session, "line");
    }
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "gg");

    let left = session.windows().focused_window();
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    assert_ne!(left, right, "the split opened a second window");
    (session, left, right)
}

#[test]
fn two_windows_on_one_buffer_scroll_independently() {
    let (mut session, left, right) = split_session(200);
    assert_eq!(first_line(&session, left), 0);
    assert_eq!(first_line(&session, right), 0);

    // The focused window scrolls to the buffer end.
    press(&mut session, 'G');
    let scrolled = first_line(&session, right);
    assert!(scrolled > 0, "the focused window followed its cursor");
    assert_eq!(
        first_line(&session, left),
        0,
        "the untouched window keeps its first visible line"
    );
    assert_eq!(
        cursor_line(&session, left),
        0,
        "the untouched window keeps its cursor"
    );

    // The focus returns to the left window, and both windows stay where they
    // were.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(first_line(&session, left), 0);
    assert_eq!(first_line(&session, right), scrolled);
    assert_eq!(cursor_line(&session, right), 199);

    // A move in the left window moves no other window.
    type_keys(&mut session, "10j");
    assert_eq!(cursor_line(&session, left), 10);
    assert_eq!(cursor_line(&session, right), 199);
    assert_eq!(first_line(&session, right), scrolled);
}

#[test]
fn two_windows_on_two_buffers_scroll_independently() {
    let directory = TempDir::new("session-window-cursors");
    let first = directory.write("first.rs", &"first\n".repeat(200));
    let second = directory.write("second.rs", &"second\n".repeat(200));
    let mut session = file_session(&directory.path);

    session.open_path(first);
    run_file_request(&mut session);
    let left = session.windows().focused_window();

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let right = session.windows().focused_window();
    session.open_path(second);
    run_file_request(&mut session);
    assert_ne!(
        session.windows().buffer(left),
        session.windows().buffer(right),
        "the two windows show two buffers"
    );

    press(&mut session, 'G');
    let scrolled = first_line(&session, right);
    assert!(scrolled > 0);
    assert_eq!(
        first_line(&session, left),
        0,
        "the window of the other buffer did not scroll"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(
        session.active_buffer().name(),
        "first.rs",
        "the focus move follows the buffer of its window"
    );
    assert_eq!(cursor_line(&session, left), 0);
    assert_eq!(first_line(&session, right), scrolled);
}

#[test]
fn a_new_split_copies_the_cursor_and_the_viewport_of_its_source() {
    let (mut session, _, right) = split_session(200);
    press(&mut session, 'G');
    let line = cursor_line(&session, right);
    assert!(first_line(&session, right) > 0);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    let created = session.windows().focused_window();
    assert_ne!(created, right);
    assert_eq!(
        cursor_line(&session, created),
        line,
        "the new window opens at the cursor of its source"
    );
    // The split halves the height of the source window, so both windows
    // reconcile to the same smaller view.
    assert_eq!(
        first_line(&session, created),
        first_line(&session, right),
        "the new window opens at the view of its source"
    );
    assert!(
        first_line(&session, created) > 0,
        "the new window did not return to the buffer start"
    );
}

#[test]
fn closing_a_window_discards_its_cursor() {
    let (mut session, left, right) = split_session(200);
    press(&mut session, 'G');
    assert!(first_line(&session, right) > 0);

    type_keys(&mut session, " q");
    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(
        first_line(&session, left),
        0,
        "the surviving window keeps its own view"
    );
    assert!(
        session.windows().state(right).is_none(),
        "the closed window discarded its view"
    );
}

#[test]
fn a_backward_jump_without_a_recorded_position_reports_the_end_of_the_list() {
    let mut session = with_text_and_no_jump(&["one", "two"]);
    assert_eq!(session.cursor().line().get(), 1);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('o'))), NOW);
    assert_eq!(
        session.cursor().line().get(),
        1,
        "an empty list moves no cursor"
    );
    assert!(
        message(&session).contains("no older position"),
        "the empty list names the end that it reached: {}",
        message(&session)
    );
}

#[test]
fn a_recorded_line_past_the_end_of_the_buffer_clamps_to_the_last_line() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    type_keys(&mut session, "jjjj");
    session.record_jump();

    // The buffer shrinks under the recorded position. The editor adjusts no
    // recorded position while the user types, so the step clamps instead.
    type_keys(&mut session, "gg");
    type_keys(&mut session, "dddddd");
    let last = session.buffer().line_count() - 1;
    assert!(
        last < 4,
        "the buffer holds fewer lines than the record names"
    );

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('o'))), NOW);
    assert_eq!(
        session.cursor().line().get(),
        last,
        "the recorded line clamps to the last line of the buffer"
    );
}

/// Builds one session over the given lines without any jump.
///
/// [`with_text`] ends on `gg`, which is a jump source, so a test that asserts
/// an empty jump list types the lines itself and leaves the cursor where the
/// last line ends.
fn with_text_and_no_jump(lines: &[&str]) -> Session {
    let mut session = session(60, 20);
    press(&mut session, 'i');
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            press_code(&mut session, KeyCode::Enter);
        }
        type_keys(&mut session, line);
    }
    press_code(&mut session, KeyCode::Esc);
    session
}

#[test]
fn the_first_line_and_last_line_motions_each_record_one_jump() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    assert_eq!(session.cursor().line().get(), 0);

    type_keys(&mut session, "G");
    assert_eq!(session.cursor().line().get(), 4);
    type_keys(&mut session, "gg");
    assert_eq!(session.cursor().line().get(), 0);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        4,
        "`Ctrl-O` returns to the line that `gg` left"
    );
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Tab` returns to the target of `gg`"
    );
}

#[test]
fn the_matching_bracket_motion_records_one_jump() {
    let mut session = with_text(&["(", "alpha", ")"]);
    assert_eq!(session.cursor().line().get(), 0);

    type_keys(&mut session, "%");
    assert_eq!(
        session.cursor().line().get(),
        2,
        "`%` reaches the matching bracket"
    );

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the opening bracket"
    );
}

#[test]
fn an_accepted_search_and_the_repeat_keys_each_record_one_jump() {
    let mut session = with_text(&["alpha", "beta", "alpha", "gamma", "alpha"]);
    type_keys(&mut session, "/alpha");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        session.cursor().line().get(),
        2,
        "the accepted query moves to the next match"
    );

    type_keys(&mut session, "n");
    assert_eq!(session.cursor().line().get(), 4);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        2,
        "`Ctrl-O` returns to the match that `n` left"
    );
    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "the next step returns to the line under the search prompt"
    );

    // `N` records its starting line as well.
    type_keys(&mut session, "N");
    assert_eq!(
        session.cursor().line().get(),
        4,
        "`N` wraps to the last match"
    );
    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the line that `N` left"
    );
}

#[test]
fn the_line_number_command_records_one_jump() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    press(&mut session, ':');
    type_keys(&mut session, "4");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.cursor().line().get(), 3);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the line under the command line"
    );
}

#[test]
fn a_word_motion_and_a_half_page_motion_record_no_jump() {
    let lines: Vec<&str> = vec!["alpha beta"; 30];
    let mut session = with_text_and_no_jump(&lines);
    assert_eq!(session.cursor().line().get(), 29);

    // Vim treats neither motion as a jump, so neither records a position.
    type_keys(&mut session, "b");
    press_ctrl(&mut session, 'u');
    let reached = session.cursor().line().get();
    assert!(reached < 29, "the half-page motion moved the cursor");

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        reached,
        "neither motion recorded a position, so nothing moves"
    );
    assert!(
        message(&session).contains("no older position"),
        "the empty list names the end that it reached: {}",
        message(&session)
    );
}

#[test]
fn a_jump_motion_that_completes_an_operator_records_no_jump() {
    let mut session = with_text_and_no_jump(&["one", "two", "three", "four"]);
    type_keys(&mut session, "kk");
    assert_eq!(session.cursor().line().get(), 1);

    // `dG` deletes to the end of the buffer. The motion serves the operator, so
    // it moves nothing on its own and records nothing, exactly as in Vim.
    type_keys(&mut session, "dG");
    assert_eq!(session.buffer().to_string(), "one\n");

    press_ctrl(&mut session, 'o');
    assert!(
        message(&session).contains("no older position"),
        "the operator target recorded nothing: {}",
        message(&session)
    );
}

#[test]
fn a_reported_deadline_always_reaches_a_transition_that_clears_it() {
    // The event loop runs one catch-up transition for a deadline that already
    // passed. A deadline that no transition can clear would keep the loop out of
    // its wait, and the editor would stop serving input. Every reported deadline
    // must therefore disappear after one tick.
    for keys in ["5", "12", " ", "5 ", "g", "5g", "z"] {
        let mut session = session(60, 20);
        type_keys(&mut session, keys);
        let Some(deadline) = session.next_deadline() else {
            continue;
        };
        session.tick(deadline);
        assert_eq!(
            session.next_deadline(),
            None,
            "the tick after the deadline of `{keys}` must clear it"
        );
    }
}

#[test]
fn a_pending_count_reports_no_deadline_at_all() {
    let mut session = session(60, 20);
    press(&mut session, '5');
    assert_eq!(
        session.next_deadline(),
        None,
        "a pending count shows no overlay, so the loop waits for the next key"
    );
    // The count still reaches the command that follows it.
    press(&mut session, 'j');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "the buffer holds one line"
    );
    assert_eq!(session.mode(), Mode::Normal);
}

/// Creates a session whose clipboard reaches its value through one command.
///
/// The command never runs. Each test returns its output through
/// [`Session::apply_clipboard_result`], exactly as the event loop does.
fn clipboard_session(lines: &[&str]) -> Session {
    with_text(lines).with_session_clipboard(SessionClipboard::deferred())
}

/// Returns the standard input of the clipboard command that waits.
fn clipboard_text(session: &mut Session) -> String {
    let request = session
        .take_clipboard_request()
        .expect("the transition queued one clipboard command");
    String::from_utf8(request.stdin).expect("the editor writes UTF-8 text")
}

/// Returns the output of one clipboard command that succeeded.
pub(super) fn clipboard_output(stdout: &str) -> ProcessOutput {
    ProcessOutput {
        status_code: Some(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

#[test]
fn a_yank_sends_the_register_value_to_the_system_clipboard() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert_eq!(
        clipboard_text(&mut session),
        "alpha\n",
        "a linewise yank carries its line ending across the boundary"
    );
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output(""))),
        Redraw::Skipped,
        "a clipboard write that succeeded reports nothing"
    );
    assert_eq!(message(&session), "");
}

#[test]
fn a_failed_clipboard_write_keeps_the_register_value() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Failed));
    assert!(
        message(&session).contains("register still holds the value"),
        "the yank succeeded, so the report names the clipboard alone: {}",
        message(&session)
    );

    // The register survived the failure, so a paste still returns the value.
    type_keys(&mut session, "p");
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn a_paste_takes_the_register_while_the_own_value_is_not_in_the_clipboard() {
    /// How far the write of the yank came when `p` follows it.
    #[derive(Clone, Copy, Debug)]
    enum Write {
        Queued,
        Running,
        Failed(ClipboardFailure),
    }

    for write in [
        Write::Queued,
        Write::Running,
        Write::Failed(ClipboardFailure::Timeout),
        Write::Failed(ClipboardFailure::Cancelled),
        Write::Failed(ClipboardFailure::Failed),
        Write::Failed(ClipboardFailure::Refused),
    ] {
        let mut session = clipboard_session(&["abcd", "efgh"]);
        press_ctrl(&mut session, 'v');
        type_keys(&mut session, "jly");
        match write {
            Write::Queued => {}
            Write::Running => {
                let _ = clipboard_text(&mut session);
            }
            Write::Failed(failure) => {
                let _ = clipboard_text(&mut session);
                let _ = session.apply_clipboard_result(Err(failure));
            }
        }

        // The clipboard still holds an older text, so the paste reads none of it
        // and keeps the block shape of the register.
        type_keys(&mut session, "p");
        assert_eq!(
            session.buffer().to_string(),
            "aabbcd\neeffgh\n",
            "{write:?}"
        );
        let waiting = session
            .take_clipboard_request()
            .map(|request| request.stdin);
        match write {
            // The write that did not start yet still happens.
            Write::Queued => assert_eq!(waiting, Some(b"ab\nef".to_vec())),
            Write::Running | Write::Failed(_) => assert_eq!(waiting, None, "{write:?}"),
        }
    }
}

#[test]
fn a_write_that_reported_no_outcome_reports_nothing() {
    for failure in [ClipboardFailure::Timeout, ClipboardFailure::Cancelled] {
        let mut session = clipboard_session(&["alpha", "beta"]);
        type_keys(&mut session, "yy");
        assert_eq!(clipboard_text(&mut session), "alpha\n");
        assert_eq!(
            session.apply_clipboard_result(Err(failure)),
            Redraw::Skipped,
            "{failure} proves no clipboard failure, so nothing changes"
        );
        assert_eq!(message(&session), "", "{failure} reports nothing");
    }
}

#[test]
fn a_cut_of_more_than_one_mebibyte_reaches_the_clipboard_and_pastes_back() {
    let long = format!("{}\n", "x".repeat(600 * 1024));
    let mut session = clipboard_session(&["alpha"]);
    for _ in 0..2 {
        type_keys(&mut session, "p");
        answer_paste(&mut session, &long);
    }

    type_keys(&mut session, "ggdG");
    let written = clipboard_text(&mut session);
    assert!(written.len() > 1024 * 1024);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));
    type_keys(&mut session, "p");
    answer_paste(&mut session, &written);

    assert_eq!(session.buffer().to_string(), format!("\n{written}"));
}

#[test]
fn a_copied_block_pastes_over_a_block_row_by_row() {
    let mut session = clipboard_session(&["abcd", "efgh", "ijkl"]);
    press_ctrl(&mut session, 'v');
    type_keys(&mut session, "jly");
    let written = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "jl");
    press_ctrl(&mut session, 'v');
    type_keys(&mut session, "jlp");
    answer_paste(&mut session, &written);

    assert_eq!(session.buffer().to_string(), "abcd\neabh\niefl\n");
}

#[test]
fn a_clipboard_write_that_a_signal_ended_reports_the_failure() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    // A signal leaves no exit status, so the command reported no success.
    let signalled = ProcessOutput {
        status_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert_eq!(
        session.apply_clipboard_result(Ok(signalled)),
        Redraw::Needed
    );
    assert!(
        message(&session).contains("register still holds the value"),
        "a proven failure still reaches the message line: {}",
        message(&session)
    );
}

#[test]
fn a_write_that_a_newer_write_displaced_reports_nothing() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    // The newer yank owns the clipboard, and the displaced write resolves from
    // internal state alone, so neither yank reports anything.
    type_keys(&mut session, "jyy");
    assert_eq!(message(&session), "");
    assert_eq!(clipboard_text(&mut session), "beta\n");
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output(""))),
        Redraw::Skipped
    );
    assert_eq!(message(&session), "");
}

#[test]
fn a_failed_clipboard_read_falls_back_to_the_internal_register() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("alpha\n")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    // A refused submission is the same expected runtime state as a failed
    // command, so the paste still applies the internal register.
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Refused));
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn a_clipboard_paste_refreshes_search_positions_before_the_next_frame() {
    let mut session = clipboard_session(&[
        "first target",
        "second target",
        "third target",
        "fourth target",
        "fifth target",
    ]);
    type_keys(&mut session, "/target");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "ggVGp");
    let _ = clipboard_text(&mut session);

    let _ = session.apply_clipboard_result(Ok(clipboard_output("one\ntwo\nthree\nfour\n")));

    let visible = session.visible();
    let search = visible.search.expect("the accepted search stays active");
    assert!(
        search
            .matches
            .iter()
            .all(|position| position.get() <= session.buffer().len_chars()),
        "the frame must not convert search positions from the longer buffer"
    );
}

#[test]
fn a_kvim_yank_pastes_with_the_shape_that_it_recorded() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert_eq!(clipboard_text(&mut session), "alpha\n");
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    // The clipboard still holds the text that kvim wrote, so the recorded
    // linewise shape applies. See `docs/clipboard.md`.
    let _ = session.apply_clipboard_result(Ok(clipboard_output("alpha\n")));
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn an_external_copy_pastes_characterwise() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("gamma")));
    assert_eq!(
        session.buffer().to_string(),
        "agammalpha\n",
        "text that kvim never wrote is characterwise"
    );
}

#[test]
fn an_external_copy_that_ends_with_a_line_ending_pastes_linewise() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("gamma\n")));
    assert_eq!(session.buffer().to_string(), "alpha\ngamma\n");
}

#[test]
fn an_oversized_clipboard_value_never_reaches_the_register() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let oversized = "b".repeat(COPIED_TEXT_BYTES_MAX + 1);
    let _ = session.apply_clipboard_result(Ok(clipboard_output(&oversized)));
    assert_eq!(
        message(&session),
        "the system clipboard holds more than 4 MiB; kvim used its own last copy"
    );
    assert_eq!(
        session.buffer().to_string(),
        "alpha\nalpha\n",
        "the paste falls back to the internal register"
    );
}

#[test]
fn a_missing_clipboard_command_is_reported_once_for_each_session() {
    // A session without an injected clipboard reaches no command at all, which
    // is the supported state of a host without a clipboard tool.
    let mut session = with_text(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert!(
        message(&session).contains("no system clipboard command"),
        "the first operation names the missing command: {}",
        message(&session)
    );
    assert!(
        session.take_clipboard_request().is_none(),
        "a host without a command runs none"
    );

    type_keys(&mut session, "yy");
    assert_eq!(
        message(&session),
        "",
        "the missing command is reported once for each session"
    );
}

#[test]
fn a_clipboard_output_without_a_pending_operation_changes_nothing() {
    let mut session = clipboard_session(&["alpha"]);
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output("gamma"))),
        Redraw::Skipped,
        "an output that no operation waits for is obsolete"
    );
    assert_eq!(session.buffer().to_string(), "alpha\n");
    assert_eq!(message(&session), "");
}

/// Returns a session whose unnamed register holds the first line, with the
/// system clipboard idle again.
pub(super) fn yanked_session(lines: &[&str]) -> Session {
    let mut session = clipboard_session(lines);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));
    session
}

/// Runs every held input that no clipboard read blocks, like the event loop.
pub(super) fn run_held(session: &mut Session) {
    while session.run_held_input() {
        refuse_language_requests(session);
    }
}

/// Answers the clipboard read that one paste waits for.
pub(super) fn answer_paste(session: &mut Session, clipboard: &str) {
    let _ = session
        .take_clipboard_request()
        .expect("the paste reads the system clipboard");
    let _ = session.apply_clipboard_result(Ok(clipboard_output(clipboard)));
}

#[test]
fn later_keys_wait_for_the_paste_and_run_in_order() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGox");
    press_code(&mut session, KeyCode::Esc);
    run_held(&mut session);
    assert_eq!(
        session.buffer().to_string(),
        "alpha\nbeta\n",
        "nothing runs while the read waits"
    );

    answer_paste(&mut session, "clip\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\nclip\nbeta\nx\n");
}

#[test]
fn a_held_count_and_key_sequence_keep_their_meaning() {
    let mut session = yanked_session(&["a", "b", "c", "d"]);

    type_keys(&mut session, "pgg2dd");
    answer_paste(&mut session, "clip\n");
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "b\nc\nd\n");
}

#[test]
fn a_failed_read_pastes_the_register_and_releases_the_keys() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGdd");
    let _ = session.take_clipboard_request();
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Cancelled));
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nalpha\n");
}

#[test]
fn an_abandoned_read_releases_the_keys() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGdd");
    let _ = session.abandon_clipboard();
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nalpha\n");
}

#[test]
fn a_full_hold_ignores_further_keys_and_says_so() {
    let mut session = yanked_session(&["alpha"]);
    press(&mut session, 'p');
    for _ in 0..HELD_INPUTS_MAX - 2 {
        press(&mut session, 'l');
    }
    type_keys(&mut session, "dd");
    assert_ne!(
        message(&session),
        HELD_INPUT_FULL_NOTE,
        "the queue is only full now"
    );

    type_keys(&mut session, "yyp");
    assert_eq!(message(&session), HELD_INPUT_FULL_NOTE);

    answer_paste(&mut session, "clip\n");
    run_held(&mut session);
    assert_eq!(
        session.buffer().to_string(),
        "alpha\n",
        "the last held key runs and the ignored ones do not"
    );
}

#[test]
fn a_second_paste_inside_the_held_input_waits_for_its_own_read() {
    let mut session = yanked_session(&["alpha"]);

    type_keys(&mut session, "ppGdd");
    answer_paste(&mut session, "one\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\none\n");

    answer_paste(&mut session, "two\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\none\n");
}

#[test]
fn a_held_paste_after_a_held_yank_takes_the_register() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGyyp");
    answer_paste(&mut session, "clip\n");
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nclip\nbeta\nbeta\n");
    assert_eq!(
        clipboard_text(&mut session),
        "beta\n",
        "the held yank still reaches the system clipboard"
    );
}

#[test]
fn a_resize_does_not_wait_for_a_paste() {
    let mut session = yanked_session(&["alpha"]);
    press(&mut session, 'p');

    let redraw = session.handle_event(
        TerminalEvent::Resize {
            columns: 30,
            rows: 8,
        },
        NOW,
    );

    assert_eq!(redraw, Redraw::Needed);
}

#[test]
fn a_named_register_carries_a_yank_to_a_paste() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "alpha\nbeta\n");

    // `"ayy` on the first line, then `"ap` on the second one.
    type_keys(&mut session, "gg\"ayy");
    type_keys(&mut session, "j\"ap");
    assert_eq!(session.buffer().to_string(), "alpha\nbeta\nalpha\n");
}

#[test]
fn the_black_hole_register_keeps_the_yanked_value() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    press_code(&mut session, KeyCode::Esc);

    // `yy` on the first line, then `"_dd` on the same line.
    type_keys(&mut session, "ggyy");
    type_keys(&mut session, "\"_dd");
    assert_eq!(session.buffer().to_string(), "beta\n");

    // The yanked line survived the delete, so `p` pastes it again.
    type_keys(&mut session, "p");
    assert_eq!(session.buffer().to_string(), "beta\nalpha\n");
}

#[test]
fn the_review_owns_the_keys_and_gives_the_layout_back_unchanged() {
    let mut session = session(80, 24);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Esc);

    let before = session.buffer().to_string();
    let scope = session.input_context().scope;

    // `<leader>gg` opens the review, which then owns every key.
    type_keys(&mut session, " gg");
    assert_eq!(session.input_context().scope, BindingScope::Review);

    // A buffer key reaches no buffer while the review stays open.
    type_keys(&mut session, "dd");
    assert_eq!(session.buffer().to_string(), before);

    // `q` leaves the review and the editor is exactly as it was.
    press(&mut session, 'q');
    assert_eq!(session.input_context().scope, scope);
    assert_eq!(session.buffer().to_string(), before);

    // The buffer answers keys again.
    type_keys(&mut session, "dd");
    assert_ne!(session.buffer().to_string(), before);
}

#[test]
fn integrated_review_uses_the_expanded_host_owned_body_height() {
    let mut session = integrated_session(80, 10);
    session.review = Some(ReviewSurface::new(
        None,
        None,
        session.settings.diff,
        session.settings.windows.resize_step_cells,
        0,
    ));
    let _ = session.open_review();

    let review = session
        .visible()
        .review
        .expect("the integrated review is open");
    assert_eq!(review.height_rows(), 8);

    session
        .set_area(Rect::new(0, 0, 80, 12))
        .expect("the larger rectangle is valid");
    assert_eq!(
        session
            .visible()
            .review
            .expect("resize keeps the integrated review open")
            .height_rows(),
        10,
    );
}

#[test]
fn the_review_asks_for_both_halves_of_the_worktree() {
    let mut session = session(80, 24);
    type_keys(&mut session, " gg");

    // The session runs no `git` itself, so both captures leave it as requests.
    let first = session
        .take_diff_request()
        .expect("the review asks for the staged half");
    let second = session
        .take_diff_request()
        .expect("the review asks for the unstaged half");
    assert_ne!(first.0, second.0, "the two requests name two sections");
    assert!(
        session.take_diff_request().is_none(),
        "the review asks for two halves and no more"
    );
}

#[test]
fn a_jump_from_the_review_moves_the_keys_to_the_window() {
    // A reader who opened the review from the file tree left the keys there.
    // The jump must reach the file, not leave the keys on the sidebar.
    let mut session = session(80, 24);
    press_ctrl(&mut session, 'e');
    assert_eq!(session.input_context().scope, BindingScope::Sidebar);

    type_keys(&mut session, " gg");
    assert_eq!(session.input_context().scope, BindingScope::Review);

    // The review holds no capture yet, so the jump reaches no file and the
    // review still gives the keys back to a buffer rather than the sidebar.
    press(&mut session, 'q');
    assert_eq!(session.input_context().scope, BindingScope::Sidebar);
}

/// The text of a buffer that holds nothing, as a new scratch buffer shows it.
const EMPTY_TEXT: &str = "\n";

/// The refusal of `:q` that names `a.txt`.
const REFUSAL_A: &str = "a.txt holds unsaved changes; save it with :w or discard it with :q!";

/// The refusal of `:qa` that names `a.txt`.
const REFUSAL_ALL_A: &str =
    "a.txt holds unsaved changes; save it with :w or discard every change with :qa!";

/// Returns a session over `a.txt` and `b.txt`, with `a.txt` in the one window.
fn two_files(label: &str) -> (TempDir, Session, BufferId, BufferId) {
    let directory = TempDir::new(label);
    let a_path = directory.write("a.txt", "alpha\n");
    let b_path = directory.write("b.txt", "beta\n");
    let mut session = file_session(&directory.path);
    let _ = session.open_initial(WorktreeRelativePath::new("a.txt").expect("a relative path"));
    run_file_request(&mut session);
    let a = session.active();
    assert_eq!(session.active_buffer().path(), Some(a_path.as_path()));
    let b = open_file(&mut session, b_path);
    let _ = session.switch_to(a);
    (directory, session, a, b)
}

/// Types one marker at the start of the buffer of the focused window.
fn mark(session: &mut Session, marker: &str) {
    type_keys(session, "ggi");
    type_keys(session, marker);
    press_code(session, KeyCode::Esc);
}

/// Returns the content of one file of the test directory.
pub(super) fn read(directory: &TempDir, name: &str) -> String {
    std::fs::read_to_string(directory.path.join(name)).expect("the file exists")
}

/// Returns the text of one loaded buffer.
pub(super) fn text_of(session: &Session, buffer: BufferId) -> String {
    session
        .buffers()
        .get(buffer)
        .expect("the buffer is loaded")
        .text()
        .to_string()
}

/// Returns whether one loaded buffer holds unsaved changes.
pub(super) fn dirty(session: &Session, buffer: BufferId) -> bool {
    session
        .buffers()
        .get(buffer)
        .expect("the buffer is loaded")
        .is_modified()
}

/// Splits the focused window and returns the new window, which has the focus.
fn split(session: &mut Session) -> WindowId {
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    session.windows().focused_window()
}

/// Returns the buffer that the focused window shows.
fn shown(session: &Session) -> BufferId {
    let buffer = session
        .windows()
        .buffer(session.windows().focused_window())
        .expect("the focused window shows a buffer");
    assert_eq!(
        buffer,
        session.active(),
        "the keys act on the visible buffer"
    );
    buffer
}

#[test]
fn quit_refuses_for_a_hidden_buffer_and_shows_it() {
    let (_directory, mut session, a, b) = two_files("quit-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);

    run_command(&mut session, "q");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
}

#[test]
fn quit_and_quit_all_name_the_focused_buffer_before_older_hidden_ones() {
    let (_directory, mut session, a, b) = two_files("quit-order");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q");

    assert_eq!(shown(&session), b);
    assert!(message(&session).starts_with("b.txt "));
    assert!(dirty(&session, a));
}

#[test]
fn a_window_close_moves_the_keys_to_the_visible_buffer() {
    for close in ["q", "space", "control"] {
        let (_directory, mut session, a, b) = two_files("quit-split-focus");
        mark(&mut session, "A");
        split(&mut session);
        let _ = session.switch_to(b);

        match close {
            "q" => run_command(&mut session, "q"),
            "space" => type_keys(&mut session, " q"),
            _ => {
                press_ctrl(&mut session, 'q');
            }
        }
        assert_eq!(session.windows().window_count(), 1, "{close}");
        assert_eq!(message(&session), "", "{close} closes without a message");
        assert_eq!(shown(&session), a, "{close}");

        mark(&mut session, "Z");
        assert_eq!(text_of(&session, a), "ZAalpha\n", "{close}");
        assert_eq!(text_of(&session, b), "beta\n", "{close}");
    }
}

#[test]
fn forced_quit_in_a_split_reads_the_file_of_a_buffer_that_no_window_shows() {
    let (_directory, mut session, a, b) = two_files("quit-discard-split");
    mark(&mut session, "A");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
    assert!(dirty(&session, a), "the visible buffer keeps its changes");
}

#[test]
fn forced_quit_keeps_the_changes_that_another_window_shows() {
    let (_directory, mut session, a, _b) = two_files("quit-discard-shared");
    mark(&mut session, "A");
    split(&mut session);

    run_command(&mut session, "q!");

    assert!(session.take_file_request().is_none(), "nothing is read");
    assert_eq!(text_of(&session, a), "Aalpha\n");
    assert!(dirty(&session, a));
}

#[test]
fn forced_quit_empties_a_buffer_without_a_file_name() {
    let mut session = modified_session();
    let scratch = session.active();
    split(&mut session);
    let _ = session.open_log();

    let _ = session.switch_to(scratch);
    let other = session
        .windows()
        .window_ids()
        .into_iter()
        .find(|window| *window != session.windows().focused_window())
        .expect("the split holds two windows");
    let log = session
        .buffers()
        .ids()
        .into_iter()
        .find(|id| *id != scratch)
        .expect("the log buffer is loaded");
    assert!(session.windows.set_buffer(other, log));

    run_command(&mut session, "q!");

    assert_eq!(text_of(&session, scratch), EMPTY_TEXT);
    assert!(!dirty(&session, scratch));
}

#[test]
fn each_forced_quit_discards_one_buffer_until_the_editor_ends() {
    let (_directory, mut session, a, b) = two_files("quit-discard-twice");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
    run_file_request(&mut session);
    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
    assert_eq!(message(&session), REFUSAL_A, "the read reports nothing");

    run_command(&mut session, "q!");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_second_forced_quit_runs_after_the_read_of_the_first_one() {
    let (_directory, mut session, _a, b) = two_files("quit-discard-early");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");
    run_command(&mut session, "q!");
    assert_eq!(session.run_state(), RunState::Running);

    run_file_request(&mut session);
    run_held(&mut session);
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn forced_quit_reads_after_the_running_file_operation() {
    let (_directory, mut session, a, b) = two_files("quit-discard-queued");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    let _ = session.switch_to(a);
    mark(&mut session, "A");
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let save = session.take_file_request().expect("the save was queued");
    let _ = session.switch_to(b);

    run_command(&mut session, "q!");
    assert!(session.take_file_request().is_none(), "the save still runs");
    let _ = session.apply_file_result(save.run());
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
}

#[test]
fn a_failed_read_keeps_a_discarded_buffer_modified() {
    let (directory, mut session, a, b) = two_files("quit-discard-failed");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    std::fs::write(directory.join("b.txt"), [0xff, 0xfe, 0x00])
        .expect("the test makes the file unreadable as text");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), "Bbeta\n");
    assert!(dirty(&session, b), "the old text never shows as saved");
    assert!(message(&session).starts_with("cannot reload "));
    run_command(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    assert_ne!(shown(&session), a);
}

#[test]
fn forced_quit_empties_a_buffer_whose_file_is_gone() {
    let (directory, mut session, _a, b) = two_files("quit-discard-gone");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    std::fs::remove_file(directory.join("b.txt")).expect("the test removes the file");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), EMPTY_TEXT);
    assert!(!dirty(&session, b));
}

#[test]
fn quit_all_focuses_the_window_that_shows_the_unsaved_buffer() {
    let (_directory, mut session, a, b) = two_files("quit-all-focus");
    mark(&mut session, "A");
    let first = session.windows().focused_window();
    split(&mut session);
    let _ = session.switch_to(b);

    run_command(&mut session, "qa");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.windows().focused_window(), first);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_ALL_A);
}

#[test]
fn quit_all_shows_a_hidden_unsaved_buffer_in_the_focused_window() {
    let (_directory, mut session, a, b) = two_files("quit-all-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    let focused = split(&mut session);

    run_command(&mut session, "qa");

    assert_eq!(session.windows().focused_window(), focused);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_ALL_A);

    run_command(&mut session, "qa!");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn quit_all_names_a_buffer_without_a_file_name() {
    let mut session = modified_session();

    run_command(&mut session, "qa");

    assert_eq!(
        message(&session),
        "[Scratch] holds unsaved changes; save it with :w <path> or discard every change with :qa!"
    );
}

#[test]
fn quit_all_without_unsaved_changes_ends_the_editor() {
    let (_directory, mut session, _a, _b) = two_files("quit-all-clean");
    split(&mut session);

    run_command(&mut session, "qa");

    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn write_quit_in_one_window_refuses_for_another_unsaved_buffer() {
    let (directory, mut session, a, b) = two_files("write-quit-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(directory.join("b.txt")).expect("the file exists"),
        "Bbeta\n"
    );
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
}

#[test]
fn write_quit_in_a_split_moves_the_keys_to_the_visible_buffer() {
    let (_directory, mut session, a, b) = two_files("write-quit-split");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(shown(&session), a);
    mark(&mut session, "Z");
    assert_eq!(text_of(&session, a), "Zalpha\n");
    assert_eq!(text_of(&session, b), "Bbeta\n");
}

#[test]
fn write_quit_over_a_changed_file_closes_nothing() {
    let (directory, mut session, a, _b) = two_files("write-quit-conflict");
    split(&mut session);
    mark(&mut session, "A");
    std::fs::write(directory.join("a.txt"), "another program\n").expect("the test writes");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 2);
    assert!(dirty(&session, a));
}

#[test]
fn a_close_key_keeps_insert_mode_and_ends_a_selection() {
    for (keys, expected) in [("i", Mode::Insert), ("v", Mode::Normal)] {
        for same_buffer in [true, false] {
            let (_directory, mut session, a, b) = two_files("close-key-mode");
            split(&mut session);
            if !same_buffer {
                let _ = session.switch_to(b);
            }
            type_keys(&mut session, keys);

            press_ctrl(&mut session, 'q');

            assert_eq!(session.windows().window_count(), 1);
            assert_eq!(shown(&session), a);
            assert_eq!(session.mode(), expected, "{keys} {same_buffer}");
            assert_eq!(session.selection(), None);
        }
    }
}

#[test]
fn a_refused_close_key_keeps_insert_mode_on_the_shown_buffer() {
    let (_directory, mut session, a, b) = two_files("close-key-refused");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    press(&mut session, 'i');

    press_ctrl(&mut session, 'q');

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(session.mode(), Mode::Insert);
    press(&mut session, 'Z');
    assert!(text_of(&session, a).contains('Z'));
    assert_eq!(text_of(&session, b), "beta\n");
}

#[test]
fn a_close_in_nested_splits_moves_the_keys_to_the_neighbor_before() {
    let (directory, mut session, a, b) = two_files("close-nested");
    let c_path = directory.write("c.txt", "gamma\n");
    let c = open_file(&mut session, c_path);
    let _ = session.switch_to(a);
    // A row of two, whose right member is a column of two.
    split(&mut session);
    let _ = session.switch_to(b);
    let _ = session.apply_command(Command::SplitInverseAdaptive, None, None, NOW);
    assert_eq!(session.windows().window_count(), 3);
    let _ = session.switch_to(c);

    run_command(&mut session, "q");
    assert_eq!(shown(&session), b, "the neighbor above takes the focus");
    run_command(&mut session, "q");
    assert_eq!(
        shown(&session),
        a,
        "the neighbor to the left takes the focus"
    );
    mark(&mut session, "Z");
    assert_eq!(text_of(&session, a), "Zalpha\n");
}

#[test]
fn write_quit_closes_the_window_that_asked_and_keeps_the_focus() {
    let (directory, mut session, a, b) = two_files("origin-write-quit");
    let left = session.windows().focused_window();
    let _ = session.switch_to(a);
    let right = split(&mut session);
    let _ = session.switch_to(b);
    let _ = session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    mark(&mut session, "A");

    run_command(&mut session, "wq");
    let _ = session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('l'))), NOW);
    run_file_request(&mut session);

    assert_eq!(session.windows().window_ids(), vec![right]);
    assert_eq!(shown(&session), b);
    assert!(read(&directory, "a.txt").contains('A'));
}

#[test]
fn write_quit_keeps_a_window_that_shows_another_buffer_now() {
    let (directory, mut session, a, b) = two_files("origin-write-quit-switched");
    let _ = session.switch_to(a);
    split(&mut session);
    mark(&mut session, "A");

    run_command(&mut session, "wq");
    let _ = session.switch_to(b);
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(shown(&session), b);
    assert!(read(&directory, "a.txt").contains('A'));
}

#[test]
fn a_loading_file_opens_in_the_window_that_asked() {
    let directory = TempDir::new("origin-open-window");
    directory.write("new.txt", "new\n");
    let mut session = file_session(&directory.path);
    let left = session.windows().focused_window();
    let right = split(&mut session);
    let scratch = session.active();

    let _ = session.open_path(directory.path.join("new.txt"));
    move_focus(&mut session, Command::FocusWindowLeft);
    run_file_request(&mut session);

    assert_eq!(session.windows().focused_window(), left);
    assert_eq!(shown(&session), scratch);
    let opened = session.windows().buffer(right).expect("the window stays");
    assert_ne!(opened, scratch);
}

#[test]
fn a_paste_lands_in_the_buffer_of_its_key() {
    let directory = TempDir::new("origin-paste-buffer");
    directory.write("new.txt", "new\n");
    let mut session =
        file_session(&directory.path).with_session_clipboard(SessionClipboard::deferred());
    let scratch = session.active();

    // A definition answer opens a file while the paste waits for the clipboard.
    press(&mut session, 'p');
    let path = WorktreeRelativePath::new("new.txt").expect("a relative path");
    let _ = session.open_now(kvim_workspace::FilePath::Contained(path), None);
    run_file_request(&mut session);
    assert_ne!(session.active(), scratch);
    answer_paste(&mut session, "clip\n");

    assert_eq!(session.buffer().to_string(), "new\n");
    assert_eq!(text_of(&session, scratch), "\nclip\n");
}

#[test]
fn the_startup_file_keeps_a_scratch_that_a_paste_waits_on() {
    let directory = TempDir::new("origin-paste-startup");
    directory.write("new.txt", "new\n");
    let mut session =
        file_session(&directory.path).with_session_clipboard(SessionClipboard::deferred());
    let scratch = session.active();
    // The host queues the startup file while the paste waits for the clipboard.
    press(&mut session, 'p');
    let _ = session.open_initial(WorktreeRelativePath::new("new.txt").expect("a relative path"));
    run_file_request(&mut session);
    answer_paste(&mut session, "clip\n");

    assert_eq!(text_of(&session, scratch), "\nclip\n");
    assert_eq!(session.buffer().to_string(), "new\n");
}

#[test]
fn a_loaded_file_resets_the_mode_and_the_key_context_together() {
    let directory = TempDir::new("origin-mode");
    directory.write("a.txt", "alpha\nbeta\n");
    let mut session = file_session(&directory.path);
    press(&mut session, 'i');
    let _ = session.open_path(directory.path.join("a.txt"));

    run_file_request(&mut session);
    assert_eq!(session.mode(), Mode::Normal);
    type_keys(&mut session, "dd");

    assert_eq!(session.buffer().to_string(), "beta\n");
}

#[test]
fn a_save_during_a_background_check_runs_after_it() {
    for (command, running) in [("w", RunState::Running), ("wq", RunState::Finished)] {
        let (directory, _path, mut session) = opened_file("origin-wait", "a.txt", "one\n");
        mark(&mut session, "A");
        let _ = report_watch_change(&mut session, &directory.path);
        let check = session.take_file_request().expect("one check runs");

        run_command(&mut session, command);
        // A save that closes the window holds every later key instead.
        if command == "w" {
            run_command(&mut session, "w");
            assert_eq!(message(&session), "one file operation is already running");
        }
        assert!(session.take_file_request().is_none());

        let _ = session.apply_file_result(check.run());
        run_file_request(&mut session);

        assert_eq!(read(&directory, "a.txt"), "Aone\n");
        assert_eq!(session.run_state(), running);
    }
}

#[test]
fn a_save_that_waits_runs_after_an_abandoned_check() {
    let (directory, _path, mut session) = opened_file("origin-wait-abandoned", "a.txt", "one\n");
    mark(&mut session, "A");
    let _ = report_watch_change(&mut session, &directory.path);
    let _check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "w");
    let _ = session.abandon_file_request(FileRequestFailure::Cancelled);
    run_file_request(&mut session);

    assert_eq!(read(&directory, "a.txt"), "Aone\n");
}

#[test]
fn an_abandoned_save_ends_the_write_of_every_buffer() {
    let (directory, mut session, a, b) = two_files("origin-save-all");
    let _ = session.switch_to(a);
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
    refuse_language_requests(&mut session);
    let _ = session.take_file_request().expect("the first write runs");
    let _ = session.abandon_file_request(FileRequestFailure::Cancelled);
    run_command(&mut session, "w");
    run_file_request(&mut session);

    assert!(session.take_file_request().is_none());
    assert_eq!(
        [read(&directory, "a.txt"), read(&directory, "b.txt")]
            .iter()
            .filter(|text| text.starts_with(['A', 'B']))
            .count(),
        1
    );
}

/// Returns the line, the column, and the first visible line of each window that
/// does not hold the focus.
fn unfocused_views(session: &Session) -> Vec<(usize, usize, usize)> {
    let windows = session.windows();
    windows
        .window_ids()
        .into_iter()
        .filter(|window| *window != windows.focused_window())
        .filter_map(|window| windows.state(window))
        .map(|state| {
            (
                state.cursor().line().get(),
                state.cursor().column().get(),
                state.first_line(),
            )
        })
        .collect()
}

/// Returns a session with numbered lines, split into two windows of one buffer.
fn split_session_with_lines(lines: usize) -> Session {
    let owned: Vec<String> = (1..=lines).map(|line| format!("line{line}")).collect();
    let borrowed: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut session = with_text(&borrowed);
    press_ctrl_code(&mut session, KeyCode::Enter);
    assert_eq!(session.windows().window_count(), 2);
    session
}

#[test]
fn a_delete_of_every_line_keeps_the_other_window_inside_the_text() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    type_keys(&mut session, "G");
    press_ctrl_code(&mut session, KeyCode::Enter);

    type_keys(&mut session, "ggdG");

    let _ = draw(&session);
    assert_eq!(unfocused_views(&session), [(0, 0, 0)]);
}

#[test]
fn the_cursor_of_another_window_moves_with_its_line() {
    let mut session = split_session_with_lines(40);
    // The other window stands on line 26, column 3, behind the focused one.
    type_keys(&mut session, "26Glll");
    press_ctrl(&mut session, 'h');
    press_ctrl(&mut session, 'k');
    type_keys(&mut session, "gg");
    let before = unfocused_views(&session);
    let (line, column, first) = before[0];
    assert_eq!((line, column), (25, 3));

    type_keys(&mut session, "5Gdd");
    let _ = draw(&session);
    assert_eq!(
        unfocused_views(&session),
        [(24, 3, first.saturating_sub(1))]
    );

    press(&mut session, 'u');
    assert_eq!(unfocused_views(&session), before);
}

#[test]
fn a_format_that_shortens_a_searched_text_renders_the_next_frame() {
    let (_directory, _path, mut session) = opened_file(
        "session-format-search",
        "flake.nix",
        "{\n\n\n\n  needle = 1;\n}\n",
    );
    press(&mut session, '/');
    type_keys(&mut session, "needle");
    press_code(&mut session, KeyCode::Enter);
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let request = session
        .take_format_request()
        .expect("the save queued one formatter run");

    let _ = session.apply_format_result(request.publish(&clipboard_output("{ }\n")));

    // No input follows the answer before the next frame.
    let _ = draw(&session);
    assert_eq!(session.buffer().to_string(), "{ }\n");
    assert!(
        session
            .search
            .as_ref()
            .is_some_and(|search| search.matches.is_empty())
    );
    assert!(session.cursor().line().get() < session.buffer().line_count());
}

#[test]
fn a_reload_under_a_pointer_drag_ends_the_drag() {
    let text = "a long line of text\n".repeat(10);
    let (directory, path, mut session) = opened_file("session-drag-reload", "a.txt", &text);
    let area = session
        .windows()
        .layout()
        .area(session.windows().focused_window())
        .expect("the window is visible");
    let _ = session.handle_event(click(area.x + 15, area.y + 8), NOW);
    std::fs::write(&path, "x\n").expect("the test file is writable");
    run_watch_reload(&mut session, &directory.path);

    let _ = session.handle_event(drag(area.x + 8, area.y + 2), NOW);

    let _ = draw(&session);
    assert_eq!(session.buffer().to_string(), "x\n");
    assert_eq!(session.mode(), Mode::Normal, "no selection starts");
    assert_eq!(session.cursor().line().get(), 0);
}

#[test]
fn an_unload_in_a_small_layout_closes_the_hidden_window_and_keeps_the_focused_one() {
    let (_directory, _path, mut session) = opened_file("session-unload-hidden", "a.txt", "a\n");
    press_ctrl_code(&mut session, KeyCode::Enter);
    let focused = session.windows().focused_window();
    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: 12,
            rows: 6,
        },
        NOW,
    );
    assert_eq!(session.windows().layout().regions().len(), 1);

    type_keys(&mut session, " x");

    assert_eq!(session.windows().window_ids(), [focused]);
    let _ = draw(&session);
}

#[path = "session_random_tests.rs"]
mod random;

/// The text of the operator tests, one line for each letter.
const OPERATOR_TEXT: &str = "a\nb\nc\nd\n";

/// Creates a session over [`OPERATOR_TEXT`] with the cursor on the first line.
fn operator_session() -> Session {
    with_text(&["a", "b", "c", "d"])
}

#[test]
fn a_key_that_names_no_target_aborts_the_operator() {
    for tail in ["xj", "xG"] {
        let mut session = operator_session();
        type_keys(&mut session, "d");
        type_keys(&mut session, tail);
        assert_eq!(session.buffer().to_string(), OPERATOR_TEXT, "d{tail}");
    }

    let mut session = operator_session();
    type_keys(&mut session, "dx");
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_count_above_the_maximum_aborts_the_operator() {
    let mut session = operator_session();
    type_keys(&mut session, "d99999j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_down_arrow_completes_a_delete_as_j_does() {
    let mut session = operator_session();
    type_keys(&mut session, "d");
    press_code(&mut session, KeyCode::Down);
    assert_eq!(session.buffer().to_string(), "c\nd\n");
}

#[test]
fn a_pointer_press_or_wheel_aborts_the_operator() {
    let area = {
        let session = operator_session();
        let windows = session.windows();
        windows
            .layout()
            .area(windows.focused_window())
            .expect("the window is visible")
    };
    let (column, row) = (area.x + 6, area.y + 2);
    for event in [
        click(column, row),
        pointer_button(column, row, PointerButton::Right),
        wheel(column, row, PointerWheelDirection::Down),
    ] {
        let mut session = operator_session();
        type_keys(&mut session, "d");
        let _ = session.handle_event(event.clone(), NOW);
        type_keys(&mut session, "j");
        assert_eq!(session.buffer().to_string(), OPERATOR_TEXT, "{event:?}");
    }
}

#[test]
fn a_paste_aborts_the_operator() {
    let mut session = operator_session();
    type_keys(&mut session, "d");
    let _ = paste(&mut session, "zz");
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn an_operator_does_not_survive_a_prompt_or_a_host_cancel() {
    let mut prompted = operator_session();
    type_keys(&mut prompted, "d");
    let _ = prompted.open_prompt(PromptKind::Search);
    press_code(&mut prompted, KeyCode::Esc);
    type_keys(&mut prompted, "j");
    assert_eq!(prompted.buffer().to_string(), OPERATOR_TEXT);

    let mut cancelled = operator_session();
    type_keys(&mut cancelled, "d");
    let _ = cancelled.cancel_pending(NOW);
    type_keys(&mut cancelled, "j");
    assert_eq!(cancelled.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn an_operator_does_not_survive_a_window_change() {
    let mut session = operator_session();
    press_ctrl_code(&mut session, KeyCode::Enter);
    let right = session.windows().focused_window();
    type_keys(&mut session, "d");
    press_ctrl(&mut session, 'h');
    press_ctrl(&mut session, 'h');
    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
    assert_ne!(session.windows().focused_window(), right, "the focus moved");
}

#[test]
fn an_operator_does_not_survive_a_buffer_switch() {
    let (directory, _path, mut session) = opened_file("session-operator-switch", "a.txt", "a\nb\n");
    directory.write("b.txt", "one two\n");
    type_keys(&mut session, "d");
    let _ = session.open(WorktreeRelativePath::new("b.txt").expect("the path is relative"));
    run_file_request(&mut session);
    assert_eq!(session.buffer().to_string(), "one two\n");

    type_keys(&mut session, "w");
    assert_eq!(session.buffer().to_string(), "one two\n");
}

#[test]
fn an_operator_does_not_survive_a_background_reload() {
    let (directory, path, mut session) = opened_file("session-operator-reload", "a.txt", "a\nb\n");
    type_keys(&mut session, "d");
    std::fs::write(&path, "one\ntwo\nthree\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    type_keys(&mut session, "j");
    assert_eq!(session.buffer().to_string(), "one\ntwo\nthree\n");
}

#[test]
fn a_host_command_completes_an_operator() {
    let mut session = operator_session();
    let _ = session.apply_command(Command::DeleteOverMotion, None, Some('a'), NOW);
    let _ = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(session.buffer().to_string(), "c\nd\n");
    type_keys(&mut session, "\"aP");
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_view_only_instance_refuses_the_operator_and_keeps_the_next_motion() {
    let mut session = operator_session().with_access(crate::embed::EditorAccess::ViewOnly);
    let refused = session.apply_command(Command::DeleteOverMotion, None, None, NOW);
    assert_eq!(refused.refusal(), Some(crate::embed::Refusal::ViewOnly));
    let moved = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(moved.refusal(), None);
    assert_eq!(session.cursor().line().get(), 1);
    assert_eq!(session.buffer().to_string(), OPERATOR_TEXT);
}

#[test]
fn a_host_save_interrupts_an_operator_and_runs() {
    let (_directory, _path, mut session) = opened_file("session-operator-save", "a.txt", "a\nb\n");
    let _ = session.apply_command(Command::DeleteOverMotion, None, None, NOW);
    let _ = session.apply_command(Command::SaveBuffer, None, None, NOW);
    assert!(session.take_file_request().is_some(), "the save is queued");

    let _ = session.apply_command(Command::MoveDown, None, None, NOW);
    assert_eq!(session.cursor().line().get(), 1);
    assert_eq!(session.buffer().to_string(), "a\nb\n");
}

const RESTORED: &str = "the unsaved changes of a.txt were restored; u brings the disk text back";
const DISCARDED: &str = "the recovery record of a.txt was discarded";
const KEPT: &str = "the recovery record of a.txt is kept; use :recover to decide";
const NO_RECORD: &str = "a.txt holds no recovery record";
const TOO_SMALL: &str = "window too small";

/// Writes `a.txt` and one recovery record for each text, the newest first.
fn crashed_file(directory: &TempDir, texts: &[&str]) -> PathBuf {
    let path = directory.write("a.txt", "disk\n");
    for (index, text) in texts.iter().enumerate().rev() {
        let first =
            write_recovery_for_open_file(directory, &path, RecoveryBaseline::saved("disk\n"), text);
        if index > 0 {
            std::fs::rename(&first, first.with_extension(format!("{index}.kvr")))
                .expect("the test moves the record to another name");
        }
    }
    // The order follows the file time, which the test must not leave to the
    // clock.
    let mut names: Vec<PathBuf> = std::fs::read_dir(directory.join("state/kvim/recovery"))
        .into_iter()
        .flatten()
        .map(|entry| entry.expect("the recovery directory is readable").path())
        .collect();
    names.sort_by_key(|name| name.as_os_str().len());
    for (age, name) in (0_u64..).zip(&names) {
        std::fs::File::options()
            .write(true)
            .open(name)
            .expect("the record exists")
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100 - age))
            .expect("the test sets the file time");
    }
    path
}

/// Opens one file of an editor that asks about its recovery records.
fn asking_session(directory: &TempDir, path: &Path) -> Session {
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(path.to_path_buf());
    run_file_request(&mut session);
    session
}

/// Returns the rows of one frame, which also shows an open question.
pub(super) fn frame_text(session: &Session) -> String {
    let buffer = draw(session);
    let area = *buffer.area();
    let mut text = String::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

/// Draws the frame and then answers with one key, and runs the file work.
fn answer_record(session: &mut Session, key: char) {
    let _ = draw(session);
    press(session, key);
    run_recovery_work(session);
}

fn asks(session: &Session) -> bool {
    frame_text(session).contains("(r)estore") || frame_text(session).contains("Later")
}

#[test]
fn each_key_of_the_dialog_decides_the_record() {
    for (key, text, records, report) in [
        ('r', "recovered\n", &["recovered\n"][..], RESTORED),
        ('d', "disk\n", &[][..], DISCARDED),
        ('l', "disk\n", &["recovered\n"][..], KEPT),
    ] {
        let directory = TempDir::new("session-question-choice");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session = asking_session(&directory, &path);
        assert!(
            frame_text(&session)
                .contains("Unsaved changes from an earlier session were found for a.txt")
        );

        answer_record(&mut session, key);

        assert!(!asks(&session), "{key} ends the question");
        assert_eq!(session.buffer().to_string(), text, "{key}");
        assert_eq!(message(&session), report, "{key}");
        holds_texts(&directory, records);
    }
}

#[test]
fn escape_and_enter_answer_later() {
    for code in [KeyCode::Esc, KeyCode::Enter] {
        let directory = TempDir::new("session-question-default");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session = asking_session(&directory, &path);

        let _ = draw(&session);
        press_code(&mut session, code);

        assert_eq!(message(&session), KEPT);
        holds_texts(&directory, &["recovered\n"]);
    }
}

#[test]
fn discard_asks_about_the_next_record_and_later_stops() {
    let directory = TempDir::new("session-question-two");
    let path = crashed_file(&directory, &["newest\n", "older\n"]);
    let mut session = asking_session(&directory, &path);
    assert!(frame_text(&session).contains("Record 1 of 2, newest first"));

    answer_record(&mut session, 'd');
    holds_texts_of_any_name(&directory, &["older\n"]);
    assert!(asks(&session), "the older record asks next");
    assert!(frame_text(&session).contains("Record 2 of 2, newest first"));
    run_command_after_later(&mut session);
    assert!(
        !frame_text(&session).contains("Record "),
        "a new round counts the one record that is left"
    );
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "older\n");
    assert!(!asks(&session));
}

/// Answers Later and then asks again with `:recover`.
fn run_command_after_later(session: &mut Session) {
    answer_record(session, 'l');
    run_command(session, "recover");
    run_recovery_work(session);
}

#[test]
fn a_failed_discard_reports_that_the_record_did_not_change() {
    let directory = TempDir::new("session-question-failed");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let records = directory.join("state/kvim/recovery");
    let writable = std::fs::metadata(&records)
        .expect("the recovery directory exists")
        .permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&records, read_only).expect("the test locks the directory");

    answer_record(&mut session, 'd');
    std::fs::set_permissions(&records, writable).expect("the test unlocks the directory");

    assert_eq!(
        message(&session),
        "cannot change the recovery record of a.txt; see :logs"
    );
    assert!(!asks(&session));
    holds_texts(&directory, &["recovered\n"]);
}

#[test]
fn restore_and_later_leave_the_other_records_unasked() {
    for key in ['r', 'l'] {
        let directory = TempDir::new("session-question-stop");
        let path = crashed_file(&directory, &["newest\n", "older\n"]);
        let mut session = asking_session(&directory, &path);

        answer_record(&mut session, key);

        assert!(!asks(&session), "{key}");
        holds_texts_of_any_name(&directory, &["newest\n", "older\n"]);
    }
}

#[test]
fn the_question_warns_about_a_changed_and_a_missing_file() {
    for (disk, first, second) in [
        (
            Some("newer\n"),
            "a.txt changed on disk after these changes were made.",
            "Restore replaces the buffer text; u brings the disk text back.",
        ),
        (
            None,
            "a.txt no longer exists on disk.",
            "Restore keeps the text in the buffer; :w creates the file again.",
        ),
    ] {
        let directory = TempDir::new("session-question-stale");
        let path = crashed_file(&directory, &["recovered\n"]);
        match disk {
            Some(text) => std::fs::write(&path, text).expect("the test changes the file"),
            None => std::fs::remove_file(&path).expect("the test removes the file"),
        }
        let session = asking_session(&directory, &path);

        let frame = frame_text(&session);
        assert!(frame.contains(first), "{frame}");
        assert!(frame.contains(second), "{frame}");
    }
}

#[test]
fn a_key_before_the_first_frame_decides_nothing() {
    let directory = TempDir::new("session-question-early");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    assert!(session.question_awaits_frame());

    key_before_the_frame(&mut session, 'd');
    run_recovery_work(&mut session);

    holds_texts(&directory, &["recovered\n"]);
    assert!(asks(&session), "the question stays open");
}

#[test]
fn a_buffer_asks_when_it_gets_the_focus() {
    let directory = TempDir::new("session-question-focus");
    let path = crashed_file(&directory, &["recovered\n"]);
    let other = directory.write("b.txt", "other\n");
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    session.open_path(other);
    run_file_request(&mut session);
    let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
    // The focus leaves the window before its file arrives.
    session.open_path(path);
    move_focus(&mut session, Command::FocusWindowLeft);
    move_focus(&mut session, Command::FocusWindowUp);
    run_file_request(&mut session);
    assert_eq!(session.active_buffer().name(), "b.txt");
    assert!(!asks(&session), "a buffer without the focus does not ask");

    let _ = session.apply_command(Command::FocusWindowRight, None, None, NOW);
    let _ = session.apply_command(Command::FocusWindowDown, None, None, NOW);

    assert_eq!(session.active_buffer().name(), "a.txt");
    assert!(asks(&session));
}

#[test]
fn a_small_window_asks_on_the_message_row() {
    let directory = TempDir::new("session-question-line");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let _ = session.set_area(Rect::new(0, 0, 100, 6));
    let question = "Unsaved changes from an earlier session were found for a.txt: (r)estore, (d)iscard, (l)ater?";
    let frame = frame_text(&session);
    assert_eq!(frame.lines().last().map(str::trim_end), Some(question));

    // The line shows no focus, so motion keys choose nothing.
    press(&mut session, 'k');
    assert!(asks(&session));
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "recovered\n");
    assert_eq!(message(&session), RESTORED);
}

/// Feeds one key that the shell read before the frame of the question.
fn key_before_the_frame(session: &mut Session, value: char) {
    let _ = session.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(value))), NOW);
}

fn resize(session: &mut Session, columns: u16, rows: u16) {
    let _ = session.handle_event(TerminalEvent::Resize { columns, rows }, NOW);
}

/// Returns the frame without any blank, so wrapped rows compare as one text.
fn frame_letters(session: &Session) -> String {
    frame_text(session)
        .chars()
        .filter(|value| !value.is_whitespace())
        .collect()
}

fn letters(text: &str) -> String {
    text.chars()
        .filter(|value| !value.is_whitespace())
        .collect()
}

#[test]
fn a_small_editor_shows_each_question_completely() {
    const RECOVERY: &str = "Unsaved changes from an earlier session were found for a.txt: \
                            (r)estore, (d)iscard, (l)ater?";
    for (columns, rows) in [(30, 8), (20, 6)] {
        let size = format!("{columns}x{rows}");
        let directory = TempDir::new("session-question-recovery-small");
        let path = crashed_file(&directory, &["recovered\n"]);
        let mut session =
            file_session(&directory.path).with_state_directory(directory.join("state"));
        resize(&mut session, columns, rows);
        session.open_path(path);
        run_file_request(&mut session);
        assert!(
            frame_letters(&session).contains(&letters(RECOVERY)),
            "{size}"
        );
        press(&mut session, 'l');
        run_recovery_work(&mut session);
        assert!(!frame_letters(&session).contains("(r)estore"), "{size}");
        holds_texts(&directory, &["recovered\n"]);

        let (directory, mut session) = asked_session("overwrite-small", "w");
        resize(&mut session, columns, rows);
        // The popup holds this short question at 30x8, and the rows hold it at
        // 20x6.
        assert!(
            frame_letters(&session).contains("Overwriteit?(y/n)")
                || frame_letters(&session).contains(&letters("Overwrite it? (y/n)")),
            "{size}"
        );
        press(&mut session, 'n');
        assert_eq!(read(&directory, "a.txt"), "changed outside\n", "{size}");
        assert_eq!(question(&session), "", "{size}");

        let (_directory, mut session) = hold_session("reload-small");
        type_an_edit(&mut session);
        resize(&mut session, columns, rows);
        run_command(&mut session, "e");
        let asked = question(&session);
        assert!(!asked.is_empty(), "{size}");
        let frame = frame_letters(&session);
        assert!(
            frame.contains(&letters(&format!("{asked} (y/n)")))
                || (frame.contains("Yes") && frame.contains("No")),
            "{size}: {frame}"
        );
    }
}

#[test]
fn an_editor_too_small_for_a_question_takes_no_key_until_it_grows() {
    let directory = TempDir::new("session-question-small");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    for (columns, rows) in [(10, 3), (1, 1), (0, 0)] {
        resize(&mut session, columns, rows);
        if rows > 1 {
            assert!(frame_letters(&session).contains(&letters(TOO_SMALL)));
        }
        for code in [
            KeyCode::Char('d'),
            KeyCode::Char('r'),
            KeyCode::Enter,
            KeyCode::Esc,
        ] {
            press_code(&mut session, code);
        }
        let _ = press_ctrl(&mut session, 'c');
        run_recovery_work(&mut session);
        holds_texts(&directory, &["recovered\n"]);
        assert!(session.confirmation.is_some(), "{columns}x{rows}");
    }

    resize(&mut session, 80, 24);
    answer_record(&mut session, 'r');
    assert_eq!(session.buffer().to_string(), "recovered\n");
}

#[test]
fn a_question_shows_over_the_picker() {
    let mut session = session(80, 24);
    type_keys(&mut session, " ff");
    session.open_confirmation("Delete one entry", ConfirmedAction::Report);

    assert!(frame_text(&session).contains("Delete one entry"));
    press(&mut session, 'n');
    assert_eq!(question(&session), "");
}

/// Opens one prompt of each kind over a workspace with two files.
fn each_prompt(run: impl Fn(&str, &mut Session)) {
    let tree = |key: char| {
        move |session: &mut Session| {
            let _ = press_ctrl(session, 'e');
            press(session, key);
        }
    };
    let typed = |keys: &'static str| move |session: &mut Session| type_keys(session, keys);
    let add_directory = |session: &mut Session| {
        let _ = press_ctrl(session, 'e');
        let _ = session.open_prompt(PromptKind::Tree(TreePrompt::AddDirectory));
    };
    let prompts: [(&str, &dyn Fn(&mut Session)); 7] = [
        ("command line", &typed(":")),
        ("search", &typed("/")),
        ("picker", &typed(" ff")),
        ("add file", &tree('a')),
        ("add directory", &add_directory),
        ("rename", &tree('r')),
        ("tree search", &tree('/')),
    ];
    for (name, open) in prompts {
        let (_directory, mut session) = hold_session("prompt-paste");
        open(&mut session);
        assert!(session.prompt.is_some(), "{name}: the keys open the prompt");
        run(name, &mut session);
    }
}

#[test]
fn a_pasted_line_break_never_enters_a_prompt_or_accepts_it() {
    each_prompt(|name, session| {
        let kind = session.prompt.as_ref().map(|prompt| prompt.kind);
        let seed = prompt_text(session);
        let cursor = session
            .prompt
            .as_ref()
            .map_or(0, |prompt| prompt.line.cursor_offset());

        let _ = paste(session, "\nq!\n");
        assert_eq!(prompt_text(session), seed, "{name}: a leading break");
        let _ = paste(session, "q!\nwq\n");

        let mut expected = seed.clone();
        expected.insert_str(cursor, "q!");
        assert_eq!(prompt_text(session), expected, "{name}");
        assert_eq!(
            session.prompt.as_ref().map(|prompt| prompt.kind),
            kind,
            "{name}"
        );
        assert_eq!(session.run_state(), RunState::Running, "{name}");
        assert!(session.take_file_request().is_none(), "{name}");
        let _ = draw(session);
    });
}

#[test]
fn a_prompt_survives_every_resize() {
    each_prompt(|name, session| {
        let _ = paste(session, "a\tb");
        let text = prompt_text(session);
        for (columns, rows) in [(20, 6), (2, 2), (1, 1), (0, 0), (1, 24), (80, 24)] {
            resize(session, columns, rows);
            if columns > 0 && rows > 0 {
                let _ = draw(session);
            }
        }
        assert_eq!(prompt_text(session), text, "{name}");
    });
}

#[test]
fn a_resize_takes_no_key_until_the_new_frame() {
    let directory = TempDir::new("session-question-resize");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    let _ = draw(&session);

    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: 100,
            rows: 6,
        },
        NOW,
    );
    key_before_the_frame(&mut session, 'd');
    run_recovery_work(&mut session);

    holds_texts(&directory, &["recovered\n"]);
    assert!(asks(&session));
}

#[test]
fn recover_asks_again_about_a_modified_buffer() {
    let directory = TempDir::new("session-question-recover");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut session = asking_session(&directory, &path);
    answer_record(&mut session, 'l');
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    run_command(&mut session, "recover");
    run_recovery_work(&mut session);
    // The own record and its lock are no record to ask about.
    assert!(!frame_text(&session).contains("another kvim"));
    assert!(!frame_text(&session).contains("Record 1 of"));
    answer_record(&mut session, 'r');

    assert_eq!(session.buffer().to_string(), "recovered\n");
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "Adisk\n");
}

#[test]
fn recover_without_a_record_reports_it() {
    let directory = TempDir::new("session-question-none");
    let path = directory.write("a.txt", "disk\n");
    let mut session = asking_session(&directory, &path);
    type_keys(&mut session, "iA");
    press_code(&mut session, KeyCode::Esc);
    run_recovery_work(&mut session);

    run_command(&mut session, "rec");
    run_recovery_work(&mut session);

    assert_eq!(message(&session), NO_RECORD);
    assert!(!asks(&session));
    holds_texts(&directory, &["Adisk\n"]);
}

#[test]
fn an_answer_about_a_taken_or_missing_record_reports_it() {
    let directory = TempDir::new("session-question-taken");
    let path = crashed_file(&directory, &["recovered\n"]);
    let mut first = asking_session(&directory, &path);
    let mut second = asking_session(&directory, &path);
    let mut third = asking_session(&directory, &path);
    answer_record(&mut first, 'r');

    answer_record(&mut second, 'd');
    assert_eq!(
        message(&second),
        "the recovery record of a.txt belongs to a running kvim process"
    );

    run_command(&mut first, "q!");
    run_recovery_work(&mut first);
    answer_record(&mut third, 'r');
    assert_eq!(
        message(&third),
        "the recovery record of a.txt no longer exists"
    );
    assert_eq!(third.buffer().to_string(), "disk\n");
}

#[test]
fn only_the_editor_that_asks_keeps_the_candidate_from_its_host() {
    let directory = TempDir::new("session-question-host");
    let path = crashed_file(&directory, &["recovered\n"]);
    let announced = |session: &mut Session| {
        std::iter::from_fn(|| session.take_event())
            .any(|event| matches!(event.event, EditorEvent::RecoveryCandidate { .. }))
    };
    let mut asking = asking_session(&directory, &path);
    assert!(asks(&asking));
    assert!(!announced(&mut asking));
    drop(asking);

    let mut host = recovery_session(&directory, &path);
    assert!(!asks(&host), "a host that decides gets no second question");
    assert!(announced(&mut host));
    // `:recover` announces the record to the host again.
    run_command(&mut host, "recover");
    run_recovery_work(&mut host);
    assert!(announced(&mut host));
    assert!(!asks(&host));
}

/// Returns a session over `a.txt` with `b.txt` beside it on disk.
fn hold_session(label: &str) -> (TempDir, Session) {
    let (directory, _path, session) = opened_file(label, "a.txt", "alpha\n");
    directory.write("b.txt", "beta\n");
    (directory, session)
}

/// Types `ix` and `Esc`, which changes the text of the focused buffer.
pub(super) fn type_an_edit(session: &mut Session) {
    type_keys(session, "ix");
    press_code(session, KeyCode::Esc);
}

#[test]
fn a_key_after_an_open_changes_the_new_file() {
    let (_directory, mut session) = hold_session("hold-open");
    let a = session.active();

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xbeta\n");
    assert_eq!(text_of(&session, a), "alpha\n");
}

#[test]
fn an_open_of_a_loaded_file_holds_nothing() {
    let (_directory, mut session) = hold_session("hold-loaded");

    run_command(&mut session, "e a.txt");
    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_failed_open_releases_the_held_keys() {
    let (directory, mut session) = hold_session("hold-failed-open");
    std::fs::write(directory.join("b.txt"), [0xff, 0xfe]).expect("the file is writable");

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_refused_file_submission_releases_the_held_keys() {
    let (_directory, mut session) = hold_session("hold-refused");

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session
        .take_file_request()
        .expect("the open needs one read");
    let _ = session.abandon_file_request(FileRequestFailure::Saturated);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_key_after_a_reload_changes_the_reloaded_text() {
    let (directory, mut session) = hold_session("hold-reload");
    directory.write("a.txt", "newer\n");

    run_command(&mut session, "e");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xnewer\n");
}

#[test]
fn a_key_after_write_quit_does_not_stop_the_close() {
    let (directory, mut session) = hold_session("hold-write-quit");
    type_an_edit(&mut session);

    run_command(&mut session, "wq");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn a_failed_write_quit_runs_the_held_keys_in_the_window() {
    let (directory, mut session) = hold_session("hold-failed-write-quit");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");

    // A read-only file is a failure that asks nothing.
    set_read_only(&directory, "a.txt");
    run_command(&mut session, "wq");
    type_keys(&mut session, "dd");
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(session.buffer().to_string(), "\n");
}

#[test]
fn a_key_waits_for_the_format_before_a_closing_save() {
    let (directory, _path, mut session) = opened_file("hold-format", "a.json", "{}\n");

    run_command(&mut session, "wq");
    refuse_language_requests(&mut session);
    let format = session
        .take_format_request()
        .expect("the save formats first");
    type_an_edit(&mut session);
    let _ = session.apply_format_result(format.publish(&clipboard_output("{ }\n")));
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.json"), "{ }\n");
}

#[test]
fn a_key_waits_for_a_closing_save_behind_a_background_check() {
    let (directory, mut session) = hold_session("hold-check");
    type_an_edit(&mut session);
    let _ = report_watch_change(&mut session, &directory.path);
    let check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "wq");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn a_key_waits_for_a_discard_behind_a_background_check() {
    let (directory, mut session, a, b) = two_files("hold-discard");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    let _ = session.switch_to(a);
    let _ = report_watch_change(&mut session, &directory.path);
    let check = session.take_file_request().expect("one check runs");

    run_command(&mut session, "q!");
    run_command(&mut session, "e a.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(text_of(&session, a), "xalpha\n");
}

#[test]
fn a_plain_write_holds_nothing() {
    let (_directory, mut session) = hold_session("hold-write");

    run_command(&mut session, "w");
    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_background_check_holds_nothing() {
    let (directory, mut session) = hold_session("hold-watch");
    let _ = report_watch_change(&mut session, &directory.path);

    type_an_edit(&mut session);

    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_full_hold_behind_a_file_operation_names_that_operation() {
    let (_directory, mut session) = hold_session("hold-full");

    run_command(&mut session, "e b.txt");
    for _ in 0..=HELD_INPUTS_MAX {
        press(&mut session, 'l');
    }

    assert_eq!(message(&session), HELD_FILE_FULL_NOTE);
}

/// Starts one background check and returns its queued read.
fn running_check(session: &mut Session, directory: &TempDir) -> FileRequest {
    let _ = report_watch_change(session, &directory.path);
    session.take_file_request().expect("one check runs")
}

/// Types `:w` over an edit of `a.txt` and returns the queued write.
fn running_write(session: &mut Session) -> FileRequest {
    type_an_edit(session);
    run_command(session, "w");
    session.take_file_request().expect("one write runs")
}

#[test]
fn an_open_during_a_background_check_runs_after_it() {
    let (directory, mut session) = hold_session("wait-check-open");
    let a = session.active();
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "xbeta\n");
    assert_eq!(text_of(&session, a), "alpha\n");
}

#[test]
fn a_reload_during_a_background_check_runs_after_it() {
    let (directory, mut session) = hold_session("wait-check-reload");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "e!");
    type_keys(&mut session, "Ay");
    press_code(&mut session, KeyCode::Esc);
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alphay\n");
}

#[test]
fn an_open_during_a_plain_write_runs_after_it() {
    let (directory, mut session) = hold_session("wait-write-open");
    let write = running_write(&mut session);

    run_command(&mut session, "e b.txt");
    type_an_edit(&mut session);
    let _ = session.apply_file_result(write.run());
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    assert_eq!(session.buffer().to_string(), "xbeta\n");
}

#[test]
fn a_write_quit_during_a_plain_write_runs_after_it() {
    let (_directory, mut session) = hold_session("wait-write-quit");
    let write = running_write(&mut session);

    run_command(&mut session, "wq");
    let _ = session.apply_file_result(write.run());
    run_file_request(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_plain_write_behind_a_check_runs_before_a_later_open() {
    let (directory, mut session) = hold_session("wait-write-then-open");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "w");
    run_command(&mut session, "e b.txt");
    let _ = session.apply_file_result(check.run());
    run_file_request(&mut session);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "beta\n");
}

#[test]
fn a_failed_operation_still_starts_the_waiting_open() {
    let (_directory, mut session) = hold_session("wait-failed");
    let write = running_write(&mut session);

    run_command(&mut session, "e b.txt");
    drop(write);
    let _ = session.abandon_file_request(FileRequestFailure::Timeout);
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "beta\n");
}

#[test]
fn a_write_of_all_buffers_finishes_before_the_waiting_open() {
    let (directory, mut session, _a, b) = two_files("wait-write-all");
    directory.write("c.txt", "gamma\n");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    type_keys(&mut session, " wa");
    run_command(&mut session, "e c.txt");
    run_file_request(&mut session);
    run_file_request(&mut session);
    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");
    assert_eq!(read(&directory, "b.txt"), "Bbeta\n");
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "gamma\n");
}

#[test]
fn a_write_of_all_buffers_waits_for_a_running_write() {
    let (directory, mut session, _a, b) = two_files("wait-all-behind-write");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "w");
    type_keys(&mut session, " wa");
    run_file_request(&mut session);
    run_file_request(&mut session);

    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");
    assert_eq!(read(&directory, "b.txt"), "Bbeta\n");
}

#[test]
fn a_write_quit_waits_for_the_format_of_an_earlier_write() {
    let (directory, _path, mut session) = opened_file("wait-format", "a.json", "{}\n");

    run_command(&mut session, "w");
    refuse_language_requests(&mut session);
    let first = session
        .take_format_request()
        .expect("the write formats first");
    run_command(&mut session, "wq");
    let _ = session.apply_format_result(first.publish(&clipboard_output("{ }\n")));
    run_file_request(&mut session);
    let second = session
        .take_format_request()
        .expect("the closing save formats after the write");
    let _ = session.apply_format_result(second.publish(&clipboard_output("{  }\n")));
    run_file_request(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.json"), "{  }\n");
}

/// Answers every queued request and runs the held input. A file request comes
/// before a format, so a format is always the slower one.
fn settle_saves(session: &mut Session) {
    for _ in 0..20 {
        refuse_language_requests(session);
        if session.run_state() == RunState::Finished {
            return;
        }
        if let Some(request) = session.take_file_request() {
            let _ = session.apply_file_result(request.run());
        } else if let Some(request) = session.take_format_request() {
            let output = clipboard_output("x{ }\n");
            let _ = session.apply_format_result(request.publish(&output));
        } else if !session.run_held_input() {
            return;
        }
    }
    panic!("the editor never becomes idle");
}

/// Whether the file of one test has a formatter.
#[derive(Clone, Copy, Debug)]
enum Save {
    Formatted,
    Plain,
}

/// One editor over one file that `:w` saves now.
struct SavedNow {
    directory: TempDir,
    session: Session,
    name: &'static str,
    /// The text that the save writes.
    saved: &'static str,
}

impl SavedNow {
    fn disk(&self) -> String {
        read(&self.directory, self.name)
    }
}

/// Opens one file, changes it, and types `:w`.
fn saved_now(label: &str, format: Save) -> SavedNow {
    let (name, text, saved) = match format {
        Save::Formatted => ("a.json", "{}\n", "x{ }\n"),
        Save::Plain => ("a.txt", "alpha\n", "xalpha\n"),
    };
    let (directory, _path, mut session) = opened_file(label, name, text);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    SavedNow {
        directory,
        session,
        name,
        saved,
    }
}

/// The save of a file with a formatter, and of one without a formatter.
const BOTH_SAVES: [Save; 2] = [Save::Formatted, Save::Plain];

#[test]
fn a_discarding_reload_waits_for_an_earlier_write() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-reload-bang", format);

        run_command(&mut file.session, "e!");
        press(&mut file.session, 'i');
        press(&mut file.session, 'y');
        settle_saves(&mut file.session);

        assert_eq!(file.disk(), file.saved, "{format:?}");
        let text = file.session.buffer().to_string();
        assert_eq!(text.replacen('y', "", 1), file.saved, "{format:?}");
    }
}

#[test]
fn a_plain_reload_after_a_write_asks_nothing() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-reload", format);

        run_command(&mut file.session, "e");
        assert_eq!(question(&file.session), "", "{format:?}");
        settle_saves(&mut file.session);

        assert_eq!(question(&file.session), "", "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
        assert_eq!(file.session.buffer().to_string(), file.saved, "{format:?}");
    }
}

#[test]
fn a_quit_after_a_write_ends_the_editor_with_the_file_saved_now() {
    for format in BOTH_SAVES {
        for command in ["q", "qa"] {
            let mut file = saved_now("after-write-quit", format);

            run_command(&mut file.session, command);
            settle_saves(&mut file.session);

            assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
            assert_eq!(file.disk(), file.saved, "{format:?} {command}");
        }
    }
}

#[test]
fn a_discarding_quit_after_a_write_keeps_the_write() {
    for format in BOTH_SAVES {
        for command in ["q!", "qa!"] {
            let mut file = saved_now("after-write-quit-bang", format);

            run_command(&mut file.session, command);
            assert_eq!(file.session.run_state(), RunState::Running, "{format:?}");
            settle_saves(&mut file.session);

            assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
            assert_eq!(file.disk(), file.saved, "{format:?} {command}");
        }
    }
}

#[test]
fn the_window_close_key_after_a_write_waits_for_it() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-close-key", format);

        press_ctrl(&mut file.session, 'q');
        settle_saves(&mut file.session);

        assert_eq!(file.session.run_state(), RunState::Finished, "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
    }
}

#[test]
fn an_unload_after_a_write_waits_for_it() {
    for format in BOTH_SAVES {
        let mut file = saved_now("after-write-unload", format);
        let buffer = file.session.active();

        type_keys(&mut file.session, " x");
        settle_saves(&mut file.session);

        assert!(file.session.buffers().get(buffer).is_none(), "{format:?}");
        assert_eq!(file.disk(), file.saved, "{format:?}");
    }
}

#[test]
fn a_quit_behind_a_waiting_write_waits_for_it() {
    let (directory, mut session) = hold_session("after-waiting-write");
    type_an_edit(&mut session);
    let check = running_check(&mut session, &directory);

    run_command(&mut session, "w");
    run_command(&mut session, "qa!");
    assert_eq!(session.run_state(), RunState::Running);
    let _ = session.apply_file_result(check.run());
    settle_saves(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

/// Removes every write permission of one file, so that `:w` refuses it.
fn set_read_only(directory: &TempDir, name: &str) {
    let path = directory.path.join(name);
    let mut permissions = std::fs::metadata(&path)
        .expect("the file exists")
        .permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions).expect("the test owns the file");
}

/// A read-only file makes the save fail.
#[test]
fn a_quit_after_a_failed_write_follows_the_quit_rules() {
    for (command, state) in [("q", RunState::Running), ("q!", RunState::Finished)] {
        let (directory, mut session) = hold_session("after-failed-write");
        type_an_edit(&mut session);
        set_read_only(&directory, "a.txt");
        run_command(&mut session, "w");

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{command}");
        assert_eq!(read(&directory, "a.txt"), "alpha\n");
        if state == RunState::Running {
            assert_eq!(
                message(&session),
                "a.txt holds unsaved changes; save it with :w or discard it with :q!"
            );
        }
    }
}

#[test]
fn a_waiting_close_of_a_window_that_is_gone_closes_nothing() {
    let mut file = saved_now("after-write-gone-window", Save::Plain);
    let _ = file
        .session
        .apply_command(Command::SplitAdaptive, None, None, NOW);
    // The split waits for nothing, so the close names the new window.
    press_ctrl(&mut file.session, 'q');
    assert_eq!(file.session.windows.window_count(), 2, "the close waits");
    let _ = file.session.windows.apply(Command::CloseWindow);
    file.session.follow_focused_window();

    settle_saves(&mut file.session);

    assert_eq!(file.session.windows.window_count(), 1);
    assert_eq!(file.session.run_state(), RunState::Running);
}

#[test]
fn a_close_that_no_save_affects_runs_at_once() {
    let mut file = saved_now("after-write-unaffected", Save::Plain);
    let other = file.directory.write("b.txt", "beta\n");
    let write = file.session.take_file_request().expect("one write runs");
    let _ = file
        .session
        .apply_command(Command::SplitAdaptive, None, None, NOW);
    let scratch = kvim_workspace::FileBuffer::scratch(&file.session.settings.files);
    let scratch = file.session.buffers.insert(scratch).expect("one free slot");
    let _ = file.session.switch_to(scratch);

    press_ctrl(&mut file.session, 'q');

    assert_eq!(file.session.windows.window_count(), 1);
    drop((write, other));
}

#[test]
fn an_open_after_a_write_keeps_the_write_in_every_order() {
    for format_first in [true, false] {
        let mut file = saved_now("after-write-open", Save::Formatted);
        file.directory.write("b.txt", "beta\n");
        refuse_language_requests(&mut file.session);
        let format = file.session.take_format_request().expect("it formats");

        run_command(&mut file.session, "e b.txt");
        let output = clipboard_output("x{ }\n");
        if format_first {
            let _ = file.session.apply_format_result(format.publish(&output));
            settle_saves(&mut file.session);
        } else {
            run_file_request(&mut file.session);
            let _ = file.session.apply_format_result(format.publish(&output));
            settle_saves(&mut file.session);
        }

        assert_eq!(file.disk(), file.saved, "{format_first}");
        assert_eq!(file.session.buffer().to_string(), "beta\n");
    }
    let mut file = saved_now("after-write-open-plain", Save::Plain);
    file.directory.write("b.txt", "beta\n");
    run_command(&mut file.session, "e b.txt");
    settle_saves(&mut file.session);
    assert_eq!(file.disk(), file.saved);
    assert_eq!(file.session.buffer().to_string(), "beta\n");
}

#[test]
fn a_format_that_ends_during_another_write_still_saves() {
    let (directory, _path, mut session) = opened_file("after-format-busy", "a.json", "{}\n");
    let json = session.active();
    let other = directory.write("b.txt", "beta\n");
    let _ = open_file(&mut session, other);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = session.take_file_request().expect("the write of b runs");
    let _ = session.switch_to(json);
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    refuse_language_requests(&mut session);
    let format = session.take_format_request().expect("a formats first");

    let output = clipboard_output("x{ }\n");
    let _ = session.apply_format_result(format.publish(&output));
    let _ = session.apply_file_result(write.run());
    settle_saves(&mut session);

    assert_eq!(read(&directory, "a.json"), "x{ }\n");
    assert_eq!(read(&directory, "b.txt"), "xbeta\n");
}

#[test]
fn a_save_inside_an_insert_session_keeps_one_undo_step() {
    let (directory, mut session, a, _) = two_files("insert-save");
    type_keys(&mut session, "iA");
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    run_file_request(&mut session);
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");

    type_keys(&mut session, "B");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(text_of(&session, a), "ABalpha\n");
    press(&mut session, 'u');
    assert_eq!(text_of(&session, a), "alpha\n");
    assert!(
        session.active_buffer().is_modified(),
        "the file holds the saved text"
    );
}

#[test]
fn a_wheel_in_insert_mode_keeps_the_cursor_behind_the_last_character() {
    let lines = vec!["abc"; 40];
    let mut session = with_text(&lines);
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let x = area.x.saturating_add(gutter);
    let y = area.y.saturating_add(WINBAR_ROWS);

    // The cursor line stays visible, so the wheel moves no cursor.
    type_keys(&mut session, "9jA");
    let _ = session.handle_event(wheel(x, y, PointerWheelDirection::Down), NOW);
    assert_eq!(
        (
            session.cursor().line().get(),
            session.cursor().column().get()
        ),
        (9, 3)
    );
    press_code(&mut session, KeyCode::Esc);
}

#[test]
fn dot_keeps_the_last_change_across_a_buffer_switch() {
    let (_directory, mut session, a, b) = two_files("repeat-switch");
    mark(&mut session, "X");
    let _ = session.switch_to(b);
    press(&mut session, '.');
    assert_eq!(text_of(&session, a), "Xalpha\n");
    assert_eq!(text_of(&session, b), "Xbeta\n");
}

#[test]
fn a_buffer_switch_or_a_click_removes_the_unused_indent() {
    let (_directory, mut session, a, b) = two_files("indent-switch");
    type_keys(&mut session, "i    x");
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, 'o');
    let _ = session.switch_to(b);
    assert_eq!(text_of(&session, a), "    xalpha\n\n");

    let _ = session.switch_to(a);
    type_keys(&mut session, "ggo");
    assert_eq!(text_of(&session, a), "    xalpha\n    \n\n");
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.settings.display, area.width);
    let _ = session.handle_event(
        click(
            area.x.saturating_add(gutter),
            area.y.saturating_add(WINBAR_ROWS),
        ),
        NOW,
    );
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(text_of(&session, a), "    xalpha\n\n\n");
}

/// Changes `a.txt` in the buffer and outside the editor, types one command, and
/// draws the question that the save asks.
fn asked_session(label: &str, command: &str) -> (TempDir, Session) {
    let (directory, mut session) = hold_session(label);
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, command);
    run_file_request(&mut session);
    assert_eq!(
        question(&session),
        "a.txt changed on disk. Overwrite it? (y/n)"
    );
    let _ = draw(&session);
    (directory, session)
}

#[test]
fn only_the_y_key_overwrites_a_changed_file() {
    // Whether the question is still open, and the text on the disk.
    for (key, open, disk) in [
        (KeyCode::Char('y'), false, "xalpha\n"),
        (KeyCode::Char('Y'), false, "xalpha\n"),
        (KeyCode::Char('n'), false, "changed outside\n"),
        (KeyCode::Esc, false, "changed outside\n"),
        (KeyCode::Enter, true, "changed outside\n"),
        (KeyCode::Char('x'), true, "changed outside\n"),
        (KeyCode::Char('h'), true, "changed outside\n"),
    ] {
        let (directory, mut session) = asked_session("overwrite-keys", "w");

        press_code(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(!question(&session).is_empty(), open, "{key:?}");
        assert_eq!(read(&directory, "a.txt"), disk, "{key:?}");
        let saved = disk == "xalpha\n";
        assert_eq!(session.buffer().is_modified(), !saved, "{key:?}");
        assert_eq!(session.buffer().to_string(), "xalpha\n", "{key:?}");
    }
}

#[test]
fn a_y_before_the_first_frame_of_the_question_writes_nothing() {
    let (directory, mut session) = hold_session("overwrite-undrawn");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "w");
    run_file_request(&mut session);

    key_before_the_frame(&mut session, 'y');

    assert!(session.take_file_request().is_none());
    assert!(!question(&session).is_empty());
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_second_change_behind_the_question_asks_again() {
    let (directory, mut session) = asked_session("overwrite-twice", "w");
    directory.write("a.txt", "a second, longer change\n");

    press(&mut session, 'y');
    run_file_request(&mut session);

    assert_eq!(
        question(&session),
        "a.txt changed on disk. Overwrite it? (y/n)"
    );
    assert_eq!(read(&directory, "a.txt"), "a second, longer change\n");
    let _ = draw(&session);
    press(&mut session, 'y');
    settle_saves(&mut session);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

#[test]
fn keys_that_were_typed_before_the_question_run_after_its_answer() {
    let (directory, mut session) = hold_session("overwrite-held");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "wq");
    // Both keys arrive while the write runs, so neither one answers.
    type_keys(&mut session, "yy");
    run_file_request(&mut session);
    let _ = draw(&session);
    run_held(&mut session);
    assert!(!question(&session).is_empty());
    assert!(session.take_file_request().is_none());

    press(&mut session, 'n');
    run_held(&mut session);

    assert_eq!(question(&session), "");
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_write_quit_with_a_changed_file_acts_as_quit_after_the_answer() {
    // The answer, the windows before it, and the state after it.
    for (key, split, state, windows) in [
        ('y', false, RunState::Finished, 1),
        ('n', false, RunState::Running, 1),
        ('y', true, RunState::Running, 1),
        ('n', true, RunState::Running, 1),
    ] {
        let (directory, mut session) = hold_session("overwrite-wq");
        type_an_edit(&mut session);
        if split {
            let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
        }
        directory.write("a.txt", "changed outside\n");
        run_command(&mut session, "wq");
        run_file_request(&mut session);
        let _ = draw(&session);

        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{key} split {split}");
        assert_eq!(
            session.windows().window_count(),
            windows,
            "{key} split {split}"
        );
        let disk = if key == 'y' {
            "xalpha\n"
        } else {
            "changed outside\n"
        };
        assert_eq!(read(&directory, "a.txt"), disk, "{key} split {split}");
    }
}

#[test]
fn a_formatting_save_asks_and_then_writes_the_formatted_text() {
    let (directory, _path, mut session) = opened_file("overwrite-format", "a.json", "{}\n");
    type_an_edit(&mut session);
    directory.write("a.json", "changed outside\n");
    run_command(&mut session, "w");
    settle_saves(&mut session);
    assert_eq!(
        question(&session),
        "a.json changed on disk. Overwrite it? (y/n)"
    );
    let _ = draw(&session);

    press(&mut session, 'y');
    settle_saves(&mut session);

    assert_eq!(read(&directory, "a.json"), "x{ }\n");
    assert!(!session.buffer().is_modified());
}

#[test]
fn a_write_of_every_buffer_asks_for_the_changed_file_and_goes_on() {
    for (key, first_disk, note) in [
        ('y', "zone\n", "2 buffers written"),
        ('n', "changed outside\n", "1 buffer written"),
    ] {
        let directory = TempDir::new("overwrite-save-all");
        let first = directory.write("first.txt", "one\n");
        let second = directory.write("second.txt", "two\n");
        let mut session = file_session(&directory.path);
        let _ = open_file(&mut session, first);
        modify_active_buffer(&mut session);
        let _ = open_file(&mut session, second);
        modify_active_buffer(&mut session);
        directory.write("first.txt", "changed outside\n");

        let _ = session.apply_command(Command::SaveAllBuffers, None, None, NOW);
        run_file_request(&mut session);
        let _ = draw(&session);
        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(read(&directory, "first.txt"), first_disk, "{key}");
        assert_eq!(read(&directory, "second.txt"), "ztwo\n", "{key}");
        assert!(message(&session).contains(note), "{}", message(&session));
    }
}

#[test]
fn a_forced_write_replaces_a_changed_file_without_a_question() {
    let (directory, mut session) = hold_session("forced-write");
    type_an_edit(&mut session);
    directory.write("a.txt", "changed outside\n");

    run_command(&mut session, "w!");
    run_file_request(&mut session);

    assert_eq!(question(&session), "");
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
}

/// Returns a session over `a.txt`, which holds an edit, beside `b.txt`, the
/// directory `dir`, and the link `link.txt` to `b.txt`.
fn write_to_session(label: &str) -> (TempDir, Session) {
    let (directory, mut session) = hold_session(label);
    std::fs::create_dir(directory.path.join("dir")).expect("the test creates a directory");
    std::os::unix::fs::symlink("b.txt", directory.path.join("link.txt"))
        .expect("the temporary directory supports links");
    type_an_edit(&mut session);
    (directory, session)
}

#[test]
fn a_write_to_a_path_copies_the_buffer_and_keeps_its_name() {
    // The command, the file that holds the buffer text after it, and whether
    // the buffer stays modified.
    for (command, file, modified) in [
        ("w c.txt", "c.txt", true),
        ("w with blank.txt", "with blank.txt", true),
        ("w ~x", "~x", true),
        ("w dir/c.txt", "dir/c.txt", true),
        ("w! b.txt", "b.txt", true),
        ("w! link.txt", "b.txt", true),
        // The own path, in any spelling that leads to it, is a plain save.
        ("w a.txt", "a.txt", false),
        ("w ./a.txt", "a.txt", false),
    ] {
        let (directory, mut session) = write_to_session("write-copy");
        let own = session.active_buffer().path().map(Path::to_path_buf);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert_eq!(read(&directory, file), "xalpha\n", "{command}");
        assert_eq!(session.active_buffer().path(), own.as_deref(), "{command}");
        assert_eq!(session.buffer().is_modified(), modified, "{command}");
        assert!(message(&session).contains("written"), "{command}");
    }
}

#[test]
fn a_write_to_a_path_that_cannot_take_it_writes_nothing() {
    for (command, refusal) in [
        (
            "w b.txt",
            "cannot save b.txt: the file exists; use :w! b.txt to overwrite it",
        ),
        (
            "w link.txt",
            "cannot save link.txt: the file exists; use :w! link.txt to overwrite it",
        ),
        ("w dir", "cannot save dir: the path is a directory"),
        ("w! dir", "cannot save dir: the path is a directory"),
        ("w zz/", "cannot save zz/: the path is a directory"),
        (
            "w no/c.txt",
            "cannot save no/c.txt: the file could not be written",
        ),
        (
            "w /c.txt",
            "cannot save /c.txt: the path is outside the worktree",
        ),
    ] {
        let (directory, mut session) = write_to_session("write-refused");

        run_command(&mut session, command);
        if session.message().is_none() {
            run_file_request(&mut session);
        }

        assert_eq!(message(&session), refusal, "{command}");
        assert_eq!(read(&directory, "a.txt"), "alpha\n", "{command}");
        assert_eq!(read(&directory, "b.txt"), "beta\n", "{command}");
        assert!(session.buffer().is_modified(), "{command}");
    }
}

#[test]
fn a_write_to_the_path_of_another_buffer_writes_nothing() {
    for command in ["w b.txt", "w! b.txt", "w! link.txt"] {
        let (directory, mut session) = write_to_session("write-loaded");
        run_command(&mut session, "e b.txt");
        run_file_request(&mut session);
        run_command(&mut session, "e a.txt");
        settle_saves(&mut session);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert!(
            message(&session).ends_with("the file is loaded in another buffer"),
            "{command}: {}",
            message(&session)
        );
        assert_eq!(read(&directory, "b.txt"), "beta\n", "{command}");
    }
}

#[test]
fn a_write_to_a_path_names_a_buffer_without_a_file() {
    let directory = TempDir::new("write-names");
    let mut session = file_session(&directory.path);
    type_an_edit(&mut session);

    run_command(&mut session, "w x.nix");
    // `settle_saves` would answer the language requests that this test reads.
    run_file_request(&mut session);
    let format = session
        .take_format_request()
        .expect("the new name has a formatter");
    let _ = session.apply_format_result(format.publish(&clipboard_output("x{ }\n")));
    run_file_request(&mut session);

    // The new name has a formatter, so the save formats first, as `:w` does.
    assert_eq!(read(&directory, "x.nix"), "x{ }\n");
    let path = directory.path.join("x.nix");
    assert_eq!(session.active_buffer().path(), Some(path.as_path()));
    assert!(!session.buffer().is_modified());
    // The language servers learn the document under its new name.
    let opened = std::iter::from_fn(|| session.take_language_request())
        .any(|request| request.path() == path);
    assert!(opened, "the named buffer reaches its language server");
}

#[test]
fn a_write_quit_to_a_path_writes_the_copy_and_then_acts_as_quit() {
    // Whether the window is split, and the state after the command.
    for (split, state) in [(true, RunState::Running), (false, RunState::Running)] {
        let (directory, mut session) = write_to_session("write-quit-copy");
        if split {
            let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
        }

        run_command(&mut session, "wq c.txt");
        settle_saves(&mut session);

        assert_eq!(read(&directory, "c.txt"), "xalpha\n", "split {split}");
        assert_eq!(session.run_state(), state, "split {split}");
        assert_eq!(session.windows().window_count(), 1, "split {split}");
        assert!(session.buffer().is_modified(), "split {split}");
    }
}

#[test]
fn a_cancel_of_the_host_keeps_the_file_and_the_window() {
    let (directory, mut session) = hold_session("overwrite-cancel");
    type_an_edit(&mut session);
    // The answer no would close one of two windows, as `:q` does.
    let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "wq");
    run_file_request(&mut session);
    assert!(!question(&session).is_empty());

    let _ = session.cancel_pending(NOW);

    assert_eq!(question(&session), "");
    assert_eq!(session.windows().window_count(), 2);
    assert!(session.take_file_request().is_none());
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_rename_through_a_linked_directory_moves_the_record_of_an_unloaded_file() {
    let directory = TempDir::new("session-recovery-linked-rename");
    std::fs::create_dir(directory.join("sub")).expect("the test creates a directory");
    std::os::unix::fs::symlink("sub", directory.join("alias")).expect("links are supported");
    let path = directory.write("sub/main.rs", "disk\n");
    write_recovery_for_open_file(
        &directory,
        &path,
        RecoveryBaseline::saved("disk\n"),
        "recovered\n",
    );
    let mut session = file_session(&directory.path).with_state_directory(directory.join("state"));
    let rename = FileOperation::Rename {
        from: WorktreeRelativePath::new("alias/main.rs").expect("the path is relative"),
        to: WorktreeRelativePath::new("alias/moved.rs").expect("the path is relative"),
    };

    // The new session reads its root directory first.
    while let Some(request) = session.take_workspace_request() {
        let _ = session.apply_workspace_result(request.run());
    }
    let change = crate::tree::TreeChange {
        operation: rename,
        named: Vec::new(),
    };
    let _ = session.queue_tree_mutation(change, Overwrite::Refuse);
    let request = session
        .take_workspace_request()
        .expect("the rename queued one request");
    let _ = session.apply_workspace_result(request.run());
    run_recovery_work(&mut session);

    drop(session);
    let reopened = recovery_session(&directory, &directory.join("sub/moved.rs"));
    assert_eq!(reopened.recovery_candidates().len(), 1);
}

#[test]
fn a_refused_unload_of_a_buffer_without_a_file_names_the_write_to_a_path() {
    let directory = TempDir::new("unload-unnamed");
    let mut session = file_session(&directory.path);
    type_an_edit(&mut session);

    type_keys(&mut session, " x");

    assert_eq!(
        message(&session),
        "the buffer holds unsaved changes; save it with :w <path> before the unload"
    );
}

/// The variables of the expansion tests, so no test reads the environment.
fn test_variables(name: &str) -> Option<OsString> {
    match name {
        "OUT" => Some("dir".into()),
        "B" => Some("b.txt".into()),
        _ => None,
    }
}

#[test]
fn a_typed_path_expands_before_the_write() {
    // The command and the file that then holds the buffer text.
    for (command, file) in [
        ("w $OUT/c.txt", "dir/c.txt"),
        ("w ${OUT}/c.txt", "dir/c.txt"),
        ("w %.bak", "a.txt.bak"),
        ("w %:h/d.txt", "d.txt"),
        ("w ~/h.txt", "dir/h.txt"),
        (r"w \$OUT", "$OUT"),
        ("w $UNSET", "$UNSET"),
        ("wq! $OUT/c.txt", "dir/c.txt"),
    ] {
        let (directory, session) = write_to_session("expand-write");
        let home = directory.path.join("dir");
        let mut session = session
            .with_variables(test_variables)
            .with_home_directory(home);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert_eq!(read(&directory, file), "xalpha\n", "{command}");
    }
}

#[test]
fn a_typed_path_expands_before_the_open() {
    let (directory, session) = write_to_session("expand-open");
    let mut session = session.with_variables(test_variables);

    run_command(&mut session, "e $B");
    run_file_request(&mut session);

    let path = directory.path.join("b.txt");
    assert_eq!(session.active_buffer().path(), Some(path.as_path()));
}

#[test]
fn a_path_that_cannot_expand_names_the_reason() {
    for (command, note) in [
        ("w %", "cannot save %: the buffer holds no file name for %"),
        (
            "e %:t",
            "cannot open %:t: the buffer holds no file name for %",
        ),
    ] {
        let directory = TempDir::new("expand-refused");
        let mut session = file_session(&directory.path);

        run_command(&mut session, command);

        assert_eq!(message(&session), note);
        assert!(session.take_file_request().is_none(), "{command}");
    }
}

#[test]
fn an_unsupported_modifier_names_itself() {
    let (_directory, mut session) = hold_session("expand-modifier");

    run_command(&mut session, "e %:t");

    assert_eq!(
        message(&session),
        "cannot open %:t: % supports no modifier but :h"
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn a_path_of_a_host_call_names_itself() {
    let (directory, session) = write_to_session("expand-host");
    let mut session = session.with_variables(test_variables);

    let _ = session.run_command_line_command(CommandLineCommand::WriteTo("$OUT".into()));
    run_file_request(&mut session);

    assert_eq!(read(&directory, "$OUT"), "xalpha\n");
}

#[test]
fn a_write_to_a_path_formats_the_own_file_and_no_copy() {
    for (command, file, text) in [
        ("w ./a.json", "a.json", "x{ }\n"),
        ("w c.json", "c.json", "x{}\n"),
    ] {
        let (directory, _path, mut session) = opened_file("write-format", "a.json", "{}\n");
        type_an_edit(&mut session);

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(read(&directory, file), text, "{command}");
    }
}

/// What one command does beside the file `a.txt`, which holds an edit, and the
/// file `b.txt`, which holds another.
struct Ended {
    command: &'static str,
    state: RunState,
    a: &'static str,
    b: &'static str,
}

#[test]
fn the_commands_that_write_and_quit_end_as_in_neovim() {
    let ended = |command, state, a, b| Ended {
        command,
        state,
        a,
        b,
    };
    for expected in [
        ended("wa", RunState::Running, "xalpha\n", "zbeta\n"),
        ended("wa!", RunState::Running, "xalpha\n", "zbeta\n"),
        ended("wqa", RunState::Finished, "xalpha\n", "zbeta\n"),
        ended("xa", RunState::Finished, "xalpha\n", "zbeta\n"),
        // Another buffer stays modified, so the close refuses.
        ended("x", RunState::Running, "xalpha\n", "beta\n"),
        ended("wq!", RunState::Running, "xalpha\n", "beta\n"),
    ] {
        let (directory, mut session, _, b) = two_files("write-and-quit");
        type_an_edit(&mut session);
        let a = session.active();
        let _ = session.switch_to(b);
        mark(&mut session, "z");
        let _ = session.switch_to(a);

        run_command(&mut session, expected.command);
        settle_saves(&mut session);

        let command = expected.command;
        assert_eq!(session.run_state(), expected.state, "{command}");
        assert_eq!(read(&directory, "a.txt"), expected.a, "{command}");
        assert_eq!(read(&directory, "b.txt"), expected.b, "{command}");
    }
}

#[test]
fn an_exit_writes_only_a_modified_buffer() {
    for (command, edit, disk) in [
        // An unmodified buffer writes nothing, even over a changed file.
        ("x", false, "changed outside\n"),
        ("x!", false, "changed outside\n"),
        ("x!", true, "xalpha\n"),
        ("wq!", true, "xalpha\n"),
        ("wq!", false, "alpha\n"),
    ] {
        let (directory, mut session) = hold_session("exit");
        if edit {
            type_an_edit(&mut session);
        }
        directory.write("a.txt", "changed outside\n");

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), RunState::Finished, "{command} {edit}");
        assert_eq!(read(&directory, "a.txt"), disk, "{command} {edit}");
    }
}

#[test]
fn a_write_quit_of_every_buffer_stays_when_the_user_keeps_a_file() {
    for (key, state, disk) in [
        ('y', RunState::Finished, "xalpha\n"),
        ('n', RunState::Running, "changed outside\n"),
    ] {
        let (directory, mut session) = asked_session("wqa-changed", "wqa");

        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{key}");
        assert_eq!(read(&directory, "a.txt"), disk, "{key}");
    }
}

#[test]
fn a_key_waits_for_the_write_of_every_buffer_that_quits() {
    let (directory, mut session) = hold_session("wqa-held");
    type_an_edit(&mut session);

    run_command(&mut session, "wqa");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    assert_eq!(session.buffer().to_string(), "xalpha\n");
}

#[test]
fn a_missing_language_server_never_replaces_the_report_of_a_save() {
    let directory = TempDir::new("save-report");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut settings = EditorSettings::default();
    settings.files.format_on_save = false;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    session.open_path(path);
    let load = session.take_file_request().expect("the open loads");
    let _ = session.apply_file_result(load.run());
    type_an_edit(&mut session);
    run_command(&mut session, "w");
    let write = session.take_file_request().expect("the save writes");
    let _ = session.apply_file_result(write.run());
    let report = message(&session);
    assert!(report.ends_with("written"), "{report}");

    refuse_language_requests(&mut session);

    assert_eq!(message(&session), report);
    assert!(
        session
            .log
            .snapshot()
            .contains("no language server serves this buffer")
    );
}
