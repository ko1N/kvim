//! The shared fixtures of the session tests.
//!
//! Each test file of the session reads its builders, its input helpers, and its
//! frame readers here, so one fixture has one owner.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use tokio_util::sync::CancellationToken;

use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};
use kvim_editor::Selection;
use kvim_input::{Command, EditedLine, PromptKind, TreePrompt};
use kvim_language::LspError;
use kvim_path::WorktreeRelativePath;
use kvim_runtime::{ProcessOutput, WatchBatch, WatchEvent, WatchKind};
use kvim_settings::{EditorSettings, WHICH_KEY_DELAY_DEFAULT};
use kvim_terminal::{
    CellPosition, Key, KeyCode, PasteText, PointerAction, PointerButton, PointerEvent,
    PointerModifiers, PointerWheel, PointerWheelDirection, TerminalEvent,
};
use kvim_ui::{CandidateCoverage, WindowId};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, Candidate, DirectoryIdentity, DirectoryListing, DurableOutcome, ExternalChange,
    FileRequest, LinkKind, PickerRequest, PickerResult, RecoveryBaseline, RecoveryRecord,
    TreeEntry, Truncation, WorkspaceResult, recovery_record_path, write_recovery_record,
};

use crate::clipboard::SessionClipboard;
use crate::completion::{CompletionOutcome, LineCompletion};
use crate::embed::EditorEvent;
use crate::language::LanguageRequestKind;
use crate::session::confirm::OpenQuestion;
use crate::session::recovery::{Change, RecoveryCheckpoint};
use crate::session::{
    RecoveryDecision, RecoveryIdentity, RecoveryRefused, Redraw, RunState, Session, YesNo,
    test_root,
};
use crate::tree::TREE_TITLE_ROWS;

pub(super) const NOW: Duration = Duration::ZERO;

pub(super) fn click(column: u16, row: u16) -> TerminalEvent {
    pointer_button(column, row, PointerButton::Left)
}

pub(super) fn pointer_button(column: u16, row: u16, button: PointerButton) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Press(button),
    ))
}

pub(super) fn drag(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Drag(PointerButton::Left),
    ))
}

pub(super) fn release(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Release(PointerButton::Left),
    ))
}

pub(super) fn release_for(event: &TerminalEvent) -> TerminalEvent {
    let TerminalEvent::Pointer(pointer) = event else {
        panic!("a click helper requires one pointer event");
    };
    release(pointer.position().column(), pointer.position().row())
}

pub(super) fn motion(column: u16, row: u16) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        PointerAction::Motion,
    ))
}

pub(super) fn pointer_action(column: u16, row: u16, action: PointerAction) -> TerminalEvent {
    TerminalEvent::Pointer(PointerEvent::new(
        CellPosition::new(column, row),
        PointerModifiers::default(),
        action,
    ))
}

/// Creates one bounded vertical wheel event at a terminal cell.
pub(super) fn wheel(column: u16, row: u16, direction: PointerWheelDirection) -> TerminalEvent {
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

pub(super) fn source_presentation_session(lines: &[&str]) -> Session {
    let directory = TempDir::new("source-presentation-session");
    directory.write("presented.rs", &format!("{}\n", lines.join("\n")));
    let mut session = file_session(&directory.path);
    session.open_path(directory.path.join("presented.rs"));
    run_file_request(&mut session);
    session
}

pub(super) fn source_presentation_split_session(lines: usize) -> (Session, WindowId, WindowId) {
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

/// Returns the published vertical border of one split session.
pub(super) fn vertical_border(session: &Session) -> kvim_ui::BorderPlacement {
    *session
        .windows
        .layout()
        .borders()
        .iter()
        .find(|placement| placement.orientation() == kvim_ui::Orientation::Vertical)
        .expect("the split publishes one vertical border")
}

///
/// No test reads the directory, because the session hands every read to the
/// bounded worker service.
pub(super) fn workspace_root() -> PathBuf {
    std::env::current_dir().expect("the test process holds a working directory")
}

/// The which-key delay of the settings that every test session holds.
pub(super) const WHICH_KEY_DELAY: Duration = WHICH_KEY_DELAY_DEFAULT;

/// Creates one sidebar session with a completed root listing.
pub(super) fn sidebar_session(entries: &[&str]) -> Session {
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

/// Returns a left click at the first visible file-sidebar entry.
pub(super) fn sidebar_first_entry_click(session: &Session) -> TerminalEvent {
    let sidebar = session.sidebar.region.expect("the sidebar is visible");
    let area = session
        .windows
        .layout()
        .area(sidebar)
        .expect("the sidebar is visible");
    click(area.x, area.y.saturating_add(TREE_TITLE_ROWS))
}

/// Creates a session over one terminal size.
pub(super) fn session(width: u16, height: u16) -> Session {
    Session::new(
        Rect::new(0, 0, width, height),
        EditorSettings::default(),
        test_root(workspace_root()),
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
pub(super) fn prompt_text(session: &Session) -> String {
    session
        .visible()
        .prompt
        .map_or_else(String::new, |prompt| prompt.line.text().to_owned())
}

/// Returns the cursor of the open prompt, counted in characters.
pub(super) fn prompt_cursor(session: &Session) -> usize {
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
pub(super) fn place_prompt_cursor(session: &mut Session, cursor: usize) {
    let prompt = session
        .prompt
        .line
        .as_mut()
        .expect("the test opened a prompt");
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
pub(super) fn completing(session: &Session) -> bool {
    session
        .visible()
        .prompt
        .is_some_and(|prompt| prompt.completion.is_some())
}

/// Returns what the open completion of the prompt shows.
///
/// A prompt without a completion reports [`CompletionOutcome::Missed`], because
/// no candidate reached its line.
pub(super) fn completion_outcome(session: &Session) -> CompletionOutcome {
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
pub(super) fn with_text(lines: &[&str]) -> Session {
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
pub(super) fn selection(session: &Session) -> Option<Selection> {
    session.selection()
}

pub(super) fn character_selection(session: &Session) -> (usize, usize) {
    let Some(Selection::Characterwise(range)) = selection(session) else {
        panic!("the drag must create a characterwise selection");
    };
    (range.start().get(), range.end().get())
}

/// Returns the key labels of the visible which-key rows.
pub(super) fn which_key_labels(session: &Session) -> Vec<String> {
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

/// Feeds one bounded bracketed-paste block.
pub(super) fn paste(session: &mut Session, text: &str) -> Redraw {
    let block = PasteText::new(text).expect("the block is bounded");
    session.handle_event(TerminalEvent::Paste(block), NOW)
}

/// Reports two messages and returns both texts, oldest first.
///
/// The second message replaces the first one on the message line, so the
/// message line alone loses the first text.
pub(super) fn report_two_messages(session: &mut Session) -> (String, String) {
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
pub(super) fn open_log(session: &mut Session, name: &str) -> Vec<String> {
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

/// The workspace files that one test walk collects, in walk order.
///
/// The walk returns absolute paths below the workspace root, so the candidates
/// hold the same shape that the file picker receives.
pub(super) fn walked_files() -> Vec<Candidate> {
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
pub(super) fn answer_completion_walk(session: &mut Session, files: Vec<Candidate>) {
    let request = session
        .take_completion_request()
        .expect("the open command line asks for one walk");
    assert!(
        matches!(
            &request,
            crate::session::CompletionWork::Walk(PickerRequest::Files { root })
                if root.as_path() == workspace_root()
        ),
        "the walk starts at the workspace root, so no candidate leaves it"
    );
    apply_completion_walk(session, files);
}

/// Presses one completion key and plays the worker for the rank that it asks.
///
/// The answer joins the frame of the key, so a test reads one result.
pub(super) fn press_completion(session: &mut Session, code: KeyCode) -> Redraw {
    let pressed = press_code(session, code);
    pressed.or(answer_completion_rank(session))
}

/// Runs the rank that the last completion key queued, as the worker does.
pub(super) fn answer_completion_rank(session: &mut Session) -> Redraw {
    // A walk that still waits for the event loop stays queued.
    let Some(rank) = session.prompt.ranks.take() else {
        return Redraw::Skipped;
    };
    let work = crate::session::CompletionWork::Rank(rank);
    session.apply_completion_work(work.run(&CancellationToken::new()))
}

/// Hands the collected files of one taken walk back to the session.
pub(super) fn apply_completion_walk(session: &mut Session, files: Vec<Candidate>) {
    assert_eq!(
        session.apply_completion_result(PickerResult::Candidates {
            query: String::new(),
            candidates: files.into(),
            coverage: CandidateCoverage::Complete,
            oversized_ignore_files: Vec::new(),
        }),
        Redraw::Skipped,
        "the list opens on the next completion key, so the frame is unchanged"
    );
}

/// Types one command line and counts the walks that it asked for.
///
/// The test plays the part of the event loop and takes the request after every
/// key, exactly as `submit_completion_work` does.
pub(super) fn walks_asked(session: &mut Session, line: &str) -> usize {
    let mut asked = 0;
    for value in line.chars() {
        press(session, value);
        if session.take_completion_request().is_some() {
            asked += 1;
        }
    }
    asked
}

/// The refusal of `:q` over the modified scratch buffer.
pub(super) const SCRATCH_REFUSAL: &str =
    "[Scratch] holds unsaved changes; save it with :w <path> or discard it with :q!";

/// Returns a session whose scratch buffer holds unsaved changes.
pub(super) fn modified_session() -> Session {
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

/// The message that the test action of a confirmation reports.
pub(super) const CONFIRMED: &str = "the confirmation reached its action";

/// Returns the focused stable answer of the open dialog.
pub(super) fn focused_answer(session: &Session) -> Option<YesNo> {
    session
        .visible()
        .confirmation
        .map(OpenQuestion::focused_answer)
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
pub(super) fn asks_a_question(session: &mut Session) -> bool {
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
pub(super) fn refuse_language_requests_with(session: &mut Session, state: impl Fn() -> LspError) {
    while let Some(request) = session.take_language_request() {
        let _ = session.apply_language_dispatch(&request, Err(state()));
    }
}

/// Changes the buffer while a closing save runs.
///
/// No key can do that (D-017), so the helper hides the save from the hold.
pub(super) fn edit_behind_save(session: &mut Session, edit: impl FnOnce(&mut Session)) {
    let hidden = std::mem::take(&mut session.files.activity);
    edit(session);
    session.files.activity = hidden;
}

/// Moves the focus by something other than a key, which the hold would keep.
pub(super) fn move_focus(session: &mut Session, command: Command) {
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

/// Runs the queued recovery jobs, as the driver does before the editor ends.
pub(super) fn run_recovery_work(session: &mut Session) {
    while let Some(checkpoint) = session.take_recovery_checkpoint() {
        let _ = session.apply_recovery_checkpoint(checkpoint.run());
    }
}

/// Returns the text that one job writes.
pub(super) fn written(checkpoint: &RecoveryCheckpoint) -> &RecoveryRecord {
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
        crate::embed::EditorPresentation::default()
            .recovery_question(crate::embed::SurfaceOwnership::HostOwned),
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

pub(super) fn record_path_of(directory: &TempDir, session: &Session) -> PathBuf {
    let target = session
        .active_buffer()
        .target()
        .expect("the active buffer has a target");
    recovery_record_path(&directory.join("state"), target)
}

pub(super) fn holds_texts_of_any_name(directory: &TempDir, expected: &[&str]) {
    let records = recovery_texts(directory);
    assert!(
        records.len() == expected.len()
            && expected
                .iter()
                .all(|expected| records.iter().any(|(_, text)| text.ends_with(expected))),
        "expected {expected:?}, found {records:?}"
    );
}

pub(super) fn write_recovery_for_open_file(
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
        BufferRevision::new(
            BufferGeneration::from_number(1),
            BufferVersion::from_number(7),
        ),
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

/// Runs one accepted decision and returns why its file work refused it.
pub(super) fn refusal(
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

/// Opens one file into the session and returns the buffer that holds it.
pub(super) fn open_file(session: &mut Session, path: PathBuf) -> BufferId {
    session.open_path(path);
    run_file_request(session);
    session.active()
}

/// One key path that closes the focused window.
#[derive(Clone, Copy)]
pub(super) enum CloseKey {
    Leader,
    Control,
}

/// Modifies the active buffer with one inserted character.
pub(super) fn modify_active_buffer(session: &mut Session) {
    press(session, 'i');
    type_keys(session, "z");
    press_code(session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());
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

/// Reports one burst that names `names` below the root, in order, and runs
/// the reload check of the loaded buffers that it queued.
pub(super) fn burst(session: &mut Session, names: &[&str]) {
    let root = session.env.root.as_path().to_path_buf();
    let mut batch = WatchBatch::default();
    for name in names {
        batch.push(
            &WatchEvent::new(
                test_root(root.clone()),
                root.join(name),
                WatchKind::Modified,
            )
            .expect("the event lies below the session root"),
        );
    }
    let _ = session.apply_watch_batch(&batch);
    if let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
}

/// Runs the reload check that one workspace change queued.
pub(super) fn run_watch_reload(session: &mut Session, root: &Path) {
    let _ = report_watch_change(session, root);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let _ = session.apply_file_result(request.run());
}

/// Returns the external-change marker of the active buffer.
pub(super) fn external(session: &Session) -> Option<ExternalChange> {
    session.active_buffer().external_change()
}

/// Opens one file in a session that has no state directory.
pub(super) fn opened_file(label: &str, name: &str, text: &str) -> (TempDir, PathBuf, Session) {
    let directory = TempDir::new(label);
    let path = directory.write(name, text);
    let mut session = file_session(&directory.path);
    session.open_path(path.clone());
    run_file_request(&mut session);
    (directory, path, session)
}

/// Returns the highlight spans that the frame reads for the active buffer.
pub(super) fn highlights(session: &Session) -> usize {
    session.visible().highlights(session.active()).len()
}

/// Opens one file in a session that has no state directory.
pub(super) fn opened(name: &str, text: &str) -> (TempDir, Session) {
    let (directory, _, session) = opened_file("session-language", name, text);
    (directory, session)
}

/// Runs the queued analysis job, like the event loop and the worker service.
pub(super) fn run_analysis(session: &mut Session) -> Redraw {
    let request = session
        .take_analysis_request()
        .expect("the buffer needs one analysis");
    let result = request.run(&CancellationToken::new());
    session.apply_analysis_result(result)
}

/// One attribute set inside another, so one level and two levels both appear.
///
/// The text names no `let`, so every level follows from the attribute sets
/// alone.
pub(super) const NESTED_ATTRIBUTE_SETS: &str = "{\n  a = {\n    b = 1;\n  };\n}\n";

/// One reported module, trimmed to the smallest shape that carries a `let`, an
/// `in` body, and one nested attribute set.
pub(super) const NIX_LET_MODULE: &str = concat!(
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

/// Returns the first visible line of one window.
pub(super) fn first_line(session: &Session, window: WindowId) -> usize {
    session
        .windows()
        .state(window)
        .expect("the window exists")
        .first_line()
}

/// Returns the cursor line of one window.
pub(super) fn cursor_line(session: &Session, window: WindowId) -> usize {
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
pub(super) fn split_session(lines: usize) -> (Session, WindowId, WindowId) {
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

/// Builds one session over the given lines without any jump.
///
/// [`with_text`] ends on `gg`, which is a jump source, so a test that asserts
/// an empty jump list types the lines itself and leaves the cursor where the
/// last line ends.
pub(super) fn with_text_and_no_jump(lines: &[&str]) -> Session {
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

/// Creates a session whose clipboard reaches its value through one command.
///
/// The command never runs. Each test returns its output through
/// [`Session::apply_clipboard_result`], exactly as the event loop does.
pub(super) fn clipboard_session(lines: &[&str]) -> Session {
    with_text(lines).with_session_clipboard(SessionClipboard::deferred())
}

/// Returns the standard input of the clipboard command that waits.
pub(super) fn clipboard_text(session: &mut Session) -> String {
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
        truncated: false,
    }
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

/// The text of a buffer that holds nothing, as a new scratch buffer shows it.
pub(super) const EMPTY_TEXT: &str = "\n";

/// The refusal of `:q` that names `a.txt`.
pub(super) const REFUSAL_A: &str =
    "a.txt holds unsaved changes; save it with :w or discard it with :q!";

/// The refusal of `:qa` that names `a.txt`.
pub(super) const REFUSAL_ALL_A: &str =
    "a.txt holds unsaved changes; save it with :w or discard every change with :qa!";

/// Returns a session over `a.txt` and `b.txt`, with `a.txt` in the one window.
pub(super) fn two_files(label: &str) -> (TempDir, Session, BufferId, BufferId) {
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
pub(super) fn mark(session: &mut Session, marker: &str) {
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
pub(super) fn split(session: &mut Session) -> WindowId {
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    session.windows().focused_window()
}

/// Returns the buffer that the focused window shows.
pub(super) fn shown(session: &Session) -> BufferId {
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

/// Returns the line, the column, and the first visible line of each window that
/// does not hold the focus.
pub(super) fn unfocused_views(session: &Session) -> Vec<(usize, usize, usize)> {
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
pub(super) fn split_session_with_lines(lines: usize) -> Session {
    let owned: Vec<String> = (1..=lines).map(|line| format!("line{line}")).collect();
    let borrowed: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut session = with_text(&borrowed);
    press_ctrl_code(&mut session, KeyCode::Enter);
    assert_eq!(session.windows().window_count(), 2);
    session
}

/// The text of the operator tests, one line for each letter.
pub(super) const OPERATOR_TEXT: &str = "a\nb\nc\nd\n";

/// Creates a session over [`OPERATOR_TEXT`] with the cursor on the first line.
pub(super) fn operator_session() -> Session {
    with_text(&["a", "b", "c", "d"])
}

pub(super) const RESTORED: &str =
    "the unsaved changes of a.txt were restored; u brings the disk text back";

pub(super) const DISCARDED: &str = "the recovery record of a.txt was discarded";

pub(super) const KEPT: &str = "the recovery record of a.txt is kept; use :recover to decide";

pub(super) const NO_RECORD: &str = "a.txt holds no recovery record";

pub(super) const TOO_SMALL: &str = "window too small";

/// Writes `a.txt` and one recovery record for each text, the newest first.
pub(super) fn crashed_file(directory: &TempDir, texts: &[&str]) -> PathBuf {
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
pub(super) fn asking_session(directory: &TempDir, path: &Path) -> Session {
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
pub(super) fn answer_record(session: &mut Session, key: char) {
    let _ = draw(session);
    press(session, key);
    run_recovery_work(session);
}

pub(super) fn asks(session: &Session) -> bool {
    frame_text(session).contains("(r)estore") || frame_text(session).contains("Later")
}

/// Answers Later and then asks again with `:recover`.
pub(super) fn run_command_after_later(session: &mut Session) {
    answer_record(session, 'l');
    run_command(session, "recover");
    run_recovery_work(session);
}

/// Feeds one key that the shell read before the frame of the question.
pub(super) fn key_before_the_frame(session: &mut Session, value: char) {
    let _ = session.handle_event(TerminalEvent::Key(Key::plain(KeyCode::Char(value))), NOW);
}

pub(super) fn resize(session: &mut Session, columns: u16, rows: u16) {
    let _ = session.handle_event(TerminalEvent::Resize { columns, rows }, NOW);
}

/// Returns the frame without any blank, so wrapped rows compare as one text.
pub(super) fn frame_letters(session: &Session) -> String {
    letters(&frame_text(session))
}

pub(super) fn letters(text: &str) -> String {
    text.chars()
        .filter(|value| !value.is_whitespace())
        .collect()
}

/// Opens one prompt of each kind over a workspace with two files.
pub(super) fn each_prompt(run: impl Fn(&str, &mut Session)) {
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
    type Prompt<'a> = (&'a str, &'a dyn Fn(&mut Session));
    let prompts: [Prompt<'_>; 7] = [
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
        assert!(
            session.prompt.line.is_some(),
            "{name}: the keys open the prompt"
        );
        run(name, &mut session);
    }
}

/// Returns a session over `a.txt` with `b.txt` beside it on disk.
pub(super) fn hold_session(label: &str) -> (TempDir, Session) {
    let (directory, _path, session) = opened_file(label, "a.txt", "alpha\n");
    directory.write("b.txt", "beta\n");
    (directory, session)
}

/// Types `ix` and `Esc`, which changes the text of the focused buffer.
pub(super) fn type_an_edit(session: &mut Session) {
    type_keys(session, "ix");
    press_code(session, KeyCode::Esc);
}

/// Starts one background check and returns its queued read.
pub(super) fn running_check(session: &mut Session, directory: &TempDir) -> FileRequest {
    let _ = report_watch_change(session, &directory.path);
    session.take_file_request().expect("one check runs")
}

/// Types `:w` over an edit of `a.txt` and returns the queued write.
pub(super) fn running_write(session: &mut Session) -> FileRequest {
    type_an_edit(session);
    run_command(session, "w");
    session.take_file_request().expect("one write runs")
}

/// Answers every queued request and runs the held input. A file request comes
/// before a format, so a format is always the slower one.
pub(super) fn settle_saves(session: &mut Session) {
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
pub(super) enum Save {
    Formatted,
    Plain,
}

/// One editor over one file that `:w` saves now.
pub(super) struct SavedNow {
    pub(super) directory: TempDir,
    pub(super) session: Session,
    name: &'static str,
    /// The text that the save writes.
    pub(super) saved: &'static str,
}

impl SavedNow {
    pub(super) fn disk(&self) -> String {
        read(&self.directory, self.name)
    }
}

/// Opens one file, changes it, and types `:w`.
pub(super) fn saved_now(label: &str, format: Save) -> SavedNow {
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
pub(super) const BOTH_SAVES: [Save; 2] = [Save::Formatted, Save::Plain];

/// Removes every write permission of one file, so that `:w` refuses it.
pub(super) fn set_read_only(directory: &TempDir, name: &str) {
    let path = directory.path.join(name);
    let mut permissions = std::fs::metadata(&path)
        .expect("the file exists")
        .permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions).expect("the test owns the file");
}

/// Changes `a.txt` in the buffer and outside the editor, types one command, and
/// draws the question that the save asks.
pub(super) fn asked_session(label: &str, command: &str) -> (TempDir, Session) {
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

/// Returns a session over `a.txt`, which holds an edit, beside `b.txt`, the
/// directory `dir`, and the link `link.txt` to `b.txt`.
pub(super) fn write_to_session(label: &str) -> (TempDir, Session) {
    let (directory, mut session) = hold_session(label);
    std::fs::create_dir(directory.path.join("dir")).expect("the test creates a directory");
    std::os::unix::fs::symlink("b.txt", directory.path.join("link.txt"))
        .expect("the temporary directory supports links");
    type_an_edit(&mut session);
    (directory, session)
}

/// The variables of the expansion tests, so no test reads the environment.
pub(super) fn test_variables(name: &str) -> Option<OsString> {
    match name {
        "OUT" => Some("dir".into()),
        "B" => Some("b.txt".into()),
        _ => None,
    }
}

/// What one command does beside the file `a.txt`, which holds an edit, and the
/// file `b.txt`, which holds another.
pub(super) struct Ended {
    pub(super) command: &'static str,
    pub(super) state: RunState,
    pub(super) a: &'static str,
    pub(super) b: &'static str,
}
