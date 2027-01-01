//! Tests for the reloads of the session.

use ratatui::layout::Rect;
use tokio_util::sync::CancellationToken;

use kvim_core::{EditTransaction, TextChange};
use kvim_input::Mode;
use kvim_path::WorktreeRelativePath;
use kvim_settings::EditorSettings;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferPathUpdate, DurableOutcome, ExternalChange, MutationOutcome, WorkspaceResult,
};

use crate::changes::ChangeKind;
use crate::language::LanguageRequest;
use crate::session::test_root;
use crate::source_presentation::{SourceAnnotation, SourcePresentation};

use super::*;
use crate::session::test_support::*;

#[test]
fn a_dirty_buffer_without_a_base_reports_the_external_change_once() {
    let (directory, path, mut session) = opened_file("session-reload-dirty", "main.rs", "one\n");

    press(&mut session, 'i');
    type_keys(&mut session, "edited ");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.buffer().is_modified());
    // A restored buffer holds no base text, so the present rule holds.
    forget_base(&mut session);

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
fn an_outside_change_reaches_the_language_server_as_an_ordinary_edit() {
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
        .expect("the outside change synchronizes the document");
    match synchronization {
        LanguageRequest::Change {
            revision, changes, ..
        } => {
            assert!(!changes.is_empty(), "the change names its ranges");
            assert_eq!(
                revision,
                session.buffer().revision(),
                "the server copy carries the revision of the changed text"
            );
        }
        other => panic!("an outside change is an ordinary edit, not {other:?}"),
    }
}

#[test]
fn a_generation_zero_analysis_is_rejected_after_reload_to_generation_one() {
    let (_directory, path, mut session) = opened_file(
        "session-reload-analysis-generation",
        "main.rs",
        "fn old() {}\n",
    );
    let buffer = session.active();
    let old = session
        .take_analysis_request()
        .expect("the generation-zero text needs analysis");

    // Only a reload that the user asks for replaces the whole text.
    std::fs::write(&path, "fn new() {}\n").expect("the file is writable");
    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    run_file_request(&mut session);

    assert_eq!(
        session.active(),
        buffer,
        "reload keeps the stable buffer identity"
    );
    assert_eq!(session.buffer().revision().generation().get(), 1);
    assert_eq!(session.buffer().version().get(), 0);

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
fn an_obsolete_outside_change_starts_one_new_check() {
    let (directory, path, mut session) = opened_file("session-follow-obsolete", "main.rs", "one\n");

    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");
    let _ = report_watch_change(&mut session, &directory.path);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let result = request.run();

    // An edit and its undo leave the buffer clean at another revision. Keys
    // wait for the check, so the test edits the buffer directly.
    let buffer = session.active();
    let text = session
        .buffers
        .get_mut(buffer)
        .expect("the buffer is loaded")
        .text_mut();
    let start = text.char_position(0).expect("the position exists");
    text.apply(EditTransaction::single(
        start,
        TextChange::insert(start, "x"),
    ))
    .expect("the edit fits");
    text.undo();
    assert!(!session.buffer().is_modified());
    let _ = session.apply_file_result(result);
    assert_eq!(
        session.buffer().to_string(),
        "one\n",
        "the obsolete change waits"
    );

    let again = session
        .take_file_request()
        .expect("an obsolete result starts one new check");
    let _ = session.apply_file_result(again.run());
    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
    assert!(
        session.take_file_request().is_none(),
        "the current result ends the checks"
    );
}

#[test]
fn an_outside_change_is_one_undo_step_and_keeps_the_generation() {
    let (directory, path, mut session) =
        opened_file("session-follow-undo", "main.rs", "one\ntwo\nthree\n");
    let generation = session.buffer().revision().generation();

    std::fs::write(&path, "one\n2\nthree\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.buffer().to_string(), "one\n2\nthree\nfour\n");
    assert!(!session.buffer().is_modified());
    assert_eq!(session.buffer().revision().generation(), generation);

    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "one\ntwo\nthree\n");
    assert!(
        session.buffer().is_modified(),
        "the text before the change is unsaved"
    );
    press_ctrl(&mut session, 'r');
    assert_eq!(session.buffer().to_string(), "one\n2\nthree\nfour\n");
    assert!(!session.buffer().is_modified());
}

#[test]
fn an_outside_change_keeps_the_cursor_and_the_first_row_of_each_window() {
    let text: String = (0..100).map(|line| format!("line {line}\n")).collect();
    let (directory, path, mut session) = opened_file("session-follow-views", "main.rs", &text);
    resize(&mut session, 80, 20);
    let first = session.windows().focused_window();
    type_keys(&mut session, "60G");
    let second = split(&mut session);
    type_keys(&mut session, "gg");
    let views = |session: &Session| {
        [first, second].map(|window| {
            let state = session
                .windows()
                .state(window)
                .expect("the window is a leaf");
            (state.cursor(), state.first_line())
        })
    };
    let before = views(&session);
    assert!(before[0].1 > 0, "the first window shows a later row");

    std::fs::write(&path, text.replace("line 99\n", "line 99, changed\n"))
        .expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert!(session.buffer().to_string().ends_with("line 99, changed\n"));
    assert_eq!(views(&session), before);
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
fn a_file_that_grew_above_the_threshold_opens_again_as_a_large_file() {
    let directory = TempDir::new("session-reload-limit");
    let path = directory.write("main.rs", "one\n");
    let mut settings = EditorSettings::default();
    settings.files.large_file_bytes = 8;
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

    // No line difference of a large file exists, so the clean buffer opens it.
    assert!(session.buffer().is_large());
    assert_eq!(external(&session), None);
    assert_eq!(
        session
            .buffer()
            .line_text(session.buffer().line_index(0).unwrap()),
        Ok("far above the limit".to_owned())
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
fn a_gained_focus_checks_the_loaded_files() {
    let (_directory, path, mut session) = opened_file("session-focus", "main.rs", "one\n");
    std::fs::write(&path, "one\ntwo\n").expect("the file is writable");

    let redraw = session.handle_event(TerminalEvent::FocusGained, NOW);
    assert_eq!(redraw, Redraw::Skipped);
    let request = session
        .take_file_request()
        .expect("the focus queued one reload check");
    let _ = session.apply_file_result(request.run());

    assert_eq!(session.buffer().to_string(), "one\ntwo\n");
}

/// Forgets the base text of the active buffer, as a restore does.
fn forget_base(session: &mut Session) {
    let buffer = session.active();
    session
        .buffers
        .get_mut(buffer)
        .expect("the buffer is loaded")
        .forget_base();
}

/// Opens one file and types `x` in front of its first line.
fn edited_file(label: &str) -> (TempDir, std::path::PathBuf, Session) {
    let (directory, path, mut session) = opened_file(label, "main.rs", "one\ntwo\nthree\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.buffer().is_modified());
    (directory, path, session)
}

/// Writes `:<command>` and runs the file request that it starts.
fn run_command(session: &mut Session, command: &str) {
    press(session, ':');
    type_keys(session, command);
    press_code(session, KeyCode::Enter);
    run_file_request(session);
}

/// Returns the conflict runs of the active buffer as `(first, end)`.
///
/// Each run also keeps a save asking (D-009).
fn conflicts(session: &Session) -> Vec<(usize, usize)> {
    let runs: Vec<_> = session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .iter()
        .filter(|range| range.kind() == ChangeKind::Conflict)
        .map(|range| (range.first(), range.end()))
        .collect();
    assert_eq!(
        !runs.is_empty(),
        session.active_buffer().has_open_conflict()
    );
    runs
}

#[test]
fn an_outside_change_beside_the_unsaved_lines_merges_as_one_undo_step() {
    let (directory, path, mut session) = edited_file("session-merge-beside");
    let generation = session.buffer().revision().generation();

    std::fs::write(&path, "one\ntwo\nthree\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.buffer().to_string(), "xone\ntwo\nthree\nfour\n");
    assert!(
        session.buffer().is_modified(),
        "the unsaved line stays unsaved"
    );
    assert_eq!(session.buffer().revision().generation(), generation);
    assert_eq!(external(&session), None);
    assert!(conflicts(&session).is_empty());
    let incoming: Vec<_> = session
        .incoming
        .ranges(session.active(), generation)
        .iter()
        .map(|range| (range.first(), range.end(), range.kind()))
        .collect();
    assert_eq!(incoming, [(3, 4, ChangeKind::Incoming)]);

    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "xone\ntwo\nthree\n");
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "one\ntwo\nthree\n");
    assert!(
        session.active_buffer().is_modified(),
        "the text of the old file is unsaved"
    );
    press_ctrl(&mut session, 'r');
    press_ctrl(&mut session, 'r');
    assert_eq!(session.buffer().to_string(), "xone\ntwo\nthree\nfour\n");
}

#[test]
fn a_save_after_a_merge_without_a_conflict_asks_nothing() {
    let (directory, path, mut session) = edited_file("session-merge-save");

    std::fs::write(&path, "one\ntwo\nthree\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    run_command(&mut session, "w");
    assert_eq!(question(&session), "");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "xone\ntwo\nthree\nfour\n"
    );
    assert!(!session.buffer().is_modified());

    // The save gives the next merge its base.
    press(&mut session, 'i');
    type_keys(&mut session, "y");
    press_code(&mut session, KeyCode::Esc);
    std::fs::write(&path, "xone\ntwo\n3\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(session.buffer().to_string(), "yxone\ntwo\n3\nfour\n");
}

#[test]
fn a_conflict_keeps_the_lines_of_the_user_without_markers() {
    let (directory, path, mut session) = edited_file("session-merge-conflict");

    std::fs::write(&path, "ONE\ntwo\nthree\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(
        session.buffer().to_string(),
        "xone\ntwo\nthree\nfour\n",
        "the change beside the conflict applies, and the user's line stays"
    );
    assert!(session.buffer().is_modified());
    assert_eq!(conflicts(&session), [(0, 1)]);
    assert_eq!(external(&session), None);
    assert_eq!(
        message(&session),
        "\"main.rs\" changed on disk; 1 change kept your lines"
    );

    // A second change below moves nothing in front of the conflict.
    std::fs::write(&path, "ONE\ntwo\nthree\nfour\nfive\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert_eq!(
        session.buffer().to_string(),
        "xone\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(conflicts(&session), [(0, 1)]);

    // An edit of the user moves the conflict with its lines.
    type_keys(&mut session, "Onew");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(conflicts(&session), [(1, 2)]);
}

#[test]
fn a_save_with_an_open_conflict_asks_and_the_forced_save_does_not() {
    let (directory, path, mut session) = edited_file("session-merge-conflict-save");

    std::fs::write(&path, "ONE!\ntwo\nthree\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);
    assert!(session.active_buffer().has_open_conflict());

    run_command(&mut session, "w");
    assert_eq!(
        question(&session),
        "main.rs changed on disk. Overwrite it? (y/n)"
    );
    press(&mut session, 'n');
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "ONE!\ntwo\nthree\n",
        "the answer no keeps the file"
    );

    run_command(&mut session, "w!");
    assert_eq!(question(&session), "");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "xone\ntwo\nthree\n"
    );
    assert!(conflicts(&session).is_empty(), "the save ends the conflict");
    assert!(!session.buffer().is_modified());
}

#[test]
fn an_obsolete_merge_starts_one_new_check() {
    let (directory, path, mut session) = edited_file("session-merge-obsolete");

    std::fs::write(&path, "one\ntwo\nthree\nfour\n").expect("the file is writable");
    let _ = report_watch_change(&mut session, &directory.path);
    let request = session
        .take_file_request()
        .expect("the burst queued one reload check");
    let result = request.run();

    // Keys wait for the check, so the test edits the buffer directly.
    let buffer = session.active();
    let text = session
        .buffers
        .get_mut(buffer)
        .expect("the buffer is loaded")
        .text_mut();
    let start = text.char_position(0).expect("the position exists");
    text.apply(EditTransaction::single(
        start,
        TextChange::insert(start, "y"),
    ))
    .expect("the edit fits");
    let _ = session.apply_file_result(result);
    assert_eq!(
        session.buffer().to_string(),
        "yxone\ntwo\nthree\n",
        "the obsolete merge waits"
    );

    let again = session
        .take_file_request()
        .expect("an obsolete result starts one new check");
    let _ = session.apply_file_result(again.run());
    assert_eq!(session.buffer().to_string(), "yxone\ntwo\nthree\nfour\n");
}
