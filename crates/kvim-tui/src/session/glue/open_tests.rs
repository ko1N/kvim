use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::layout::Rect;

use kvim_input::{Command, Mode};
use kvim_path::FileLocation;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::FileRequest;
use kvim_workspace::temp::TempDir;

/// The buffers that the long-list test opens, above the old limit of 128.
const BUFFERS_OPENED: usize = 140;

use crate::__private::EditorEvent;
use crate::clipboard::SessionClipboard;
use crate::language::PendingPosition;
use crate::session::messages::MessageLevel;
use crate::session::{RecoveryDecision, RunState, UnconfirmedWrite};

use super::*;
use crate::session::file_ops::open::FileReach;
use crate::session::test_support::*;

fn layout(label: &str) -> TempDir {
    let base = TempDir::new(label);
    base.dir("ws/sub");
    base.dir("out/deep");
    base.write("ws/in.txt", "in\n");
    base.write("out/far.txt", "far\n");
    base
}

fn reaching(base: &TempDir) -> Session {
    file_session(&base.join("ws"))
        .with_file_reach(FileReach::AnyPath)
        .with_state_directory(base.join("state"))
}

/// Runs `:e` and the read that it queues, if it queues one.
fn edit(session: &mut Session, typed: &str) {
    run_command(session, &format!("e {typed}"));
    refuse_language_requests(session);
    if let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
}

/// Runs every queued file request.
fn run_files(session: &mut Session) {
    loop {
        refuse_language_requests(session);
        let Some(request) = session.take_file_request() else {
            return;
        };
        let _ = session.apply_file_result(request.run());
    }
}

fn run_recovery(session: &mut Session) {
    while let Some(checkpoint) = session.take_recovery_checkpoint() {
        let _ = session.apply_recovery_checkpoint(checkpoint.run());
    }
}

fn events(session: &mut Session) -> Vec<EditorEvent> {
    std::iter::from_fn(|| session.take_event())
        .map(|published| published.event)
        .collect()
}

fn disk(base: &TempDir, name: &str) -> String {
    fs::read_to_string(base.join(name)).expect("the file is readable")
}

#[test]
fn every_name_of_one_file_shows_one_buffer() {
    let base = layout("files-one-buffer");
    symlink("../out/far.txt", base.join("ws/link")).expect("the test creates a link");
    symlink("../ws/in.txt", base.join("out/back")).expect("the test creates a link");
    let far = base.join("out/far.txt");
    let mut session = reaching(&base);

    edit(&mut session, "../out/far.txt");
    let outside = session.active();
    for typed in [
        far.to_str().expect("the path is text"),
        "link",
        "sub/../../out/far.txt",
    ] {
        edit(&mut session, "in.txt");
        edit(&mut session, typed);
        assert_eq!(session.active(), outside, "{typed}");
    }
    assert_eq!(session.active_buffer().path(), Some(far.as_path()));

    edit(&mut session, "in.txt");
    let inside = session.active();
    edit(&mut session, "../out/back");
    assert_eq!(session.active(), inside, "a path back into the workspace");
    assert!(session.status().path.is_some());
    assert_eq!(session.buffers().len(), 3, "a scratch and two files");
}

#[test]
fn an_outside_file_saves_and_keeps_its_undo_across_a_restart() {
    let base = layout("files-undo");
    let far = base.join("out/far.txt");
    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    assert_eq!(session.status().path, None);
    assert_eq!(session.status().outside, Some(far.as_path()));
    type_an_edit(&mut session);
    let _ = events(&mut session);

    run_command(&mut session, "w");
    run_files(&mut session);

    assert_eq!(disk(&base, "out/far.txt"), session.buffer().to_string());
    assert!(events(&mut session).contains(&EditorEvent::FileWritten {
        path: FileLocation::Outside(far),
    }));

    drop(session);
    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "far\n");
}

#[test]
fn a_crash_leaves_a_recovery_record_of_an_outside_file() {
    let base = layout("files-recovery");
    let far = base.join("out/far.txt");
    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    type_an_edit(&mut session);
    let typed = session.buffer().to_string();
    run_recovery(&mut session);
    drop(session);

    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    let identity = session
        .recovery_candidates()
        .first()
        .expect("the record is listed")
        .0
        .clone();
    assert_eq!(identity.path(), &FileLocation::Outside(far));
    session
        .decide_recovery(&identity, RecoveryDecision::Restore)
        .expect("the candidate is listed");
    run_recovery(&mut session);
    assert_eq!(session.buffer().to_string(), typed);
}

#[test]
fn a_changed_outside_file_asks_before_the_write() {
    let base = layout("files-conflict");
    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    type_an_edit(&mut session);
    base.write("out/far.txt", "theirs, and longer\n");

    run_command(&mut session, "w");
    run_files(&mut session);
    assert_ne!(question(&session), "");
    assert_eq!(disk(&base, "out/far.txt"), "theirs, and longer\n");

    // A question takes an answer only after the screen showed it.
    let _ = draw(&session);
    let _ = answer(&mut session, "y");
    run_files(&mut session);
    assert_eq!(disk(&base, "out/far.txt"), session.buffer().to_string());
}

#[test]
fn a_write_to_an_outside_path_never_overwrites_or_creates_a_directory() {
    let base = layout("files-write-to");
    base.write("out/kept.txt", "kept\n");
    let mut session = reaching(&base);
    edit(&mut session, "in.txt");

    for (line, expected) in [
        (
            "w ../out/kept.txt",
            "cannot save: the file exists; use :w! ../out/kept.txt to overwrite it",
        ),
        (
            "w ../out/none/new.txt",
            "cannot save: the file could not be written (../out/none/new.txt)",
        ),
        ("w ../out", "cannot save: the path is a directory (../out)"),
    ] {
        run_command(&mut session, line);
        run_files(&mut session);
        assert_eq!(message(&session), expected, "{line}");
    }
    assert_eq!(disk(&base, "out/kept.txt"), "kept\n");
    assert!(!base.join("out/none").exists());

    run_command(&mut session, "w! ../out/kept.txt");
    run_files(&mut session);
    assert_eq!(disk(&base, "out/kept.txt"), "in\n");
}

#[test]
fn a_renamed_parent_directory_takes_no_save() {
    let base = layout("files-renamed-parent");
    base.write("out/deep/note", "first\n");
    let mut session = reaching(&base);
    edit(&mut session, "../out/deep/note");
    type_an_edit(&mut session);
    fs::rename(base.join("out/deep"), base.join("out/moved")).expect("the test renames");

    run_command(&mut session, "w");
    run_files(&mut session);

    assert!(session.buffer().is_modified());
    assert_eq!(disk(&base, "out/moved/note"), "first\n");
    assert!(!base.join("out/deep").exists());
    assert!(
        message(&session).starts_with("cannot save: "),
        "{}",
        message(&session)
    );
}

#[test]
fn save_all_and_quit_writes_the_files_on_both_sides() {
    for line in ["wa", "wqa"] {
        let base = layout("files-save-all");
        let mut session = reaching(&base);
        for name in ["in.txt", "../out/far.txt"] {
            edit(&mut session, name);
            type_an_edit(&mut session);
        }

        run_command(&mut session, line);
        run_files(&mut session);

        assert_ne!(disk(&base, "ws/in.txt"), "in\n", "{line}");
        assert_ne!(disk(&base, "out/far.txt"), "far\n", "{line}");
        let finished = session.run_state() == RunState::Finished;
        assert_eq!(finished, line == "wqa", "{line}");
    }
}

#[test]
fn a_quit_over_a_hanging_save_names_the_outside_file() {
    let base = layout("files-ctrl-c");
    let far = base.join("out/far.txt");
    let mut session = reaching(&base);
    edit(&mut session, "../out/far.txt");
    type_an_edit(&mut session);
    let _ = events(&mut session);
    run_command(&mut session, "wq");
    refuse_language_requests(&mut session);
    let _hanging: FileRequest = session.take_file_request().expect("the save is queued");

    press_ctrl(&mut session, 'c');

    assert_eq!(session.run_state(), RunState::Finished);
    let notes: Vec<String> = session
        .take_unconfirmed_writes()
        .iter()
        .filter_map(UnconfirmedWrite::report)
        .collect();
    let expected = format!("cannot confirm the save of {}", far.display());
    assert!(
        notes.len() == 1 && notes[0].starts_with(&expected),
        "{notes:?}"
    );
    assert!(
        events(&mut session).contains(&EditorEvent::SaveReconciliationRequired {
            path: FileLocation::Outside(far),
        })
    );
}

#[test]
fn the_border_refuses_every_file_outside() {
    let base = layout("files-border");
    symlink("../out/far.txt", base.join("ws/link")).expect("the test creates a link");
    let far = base.join("out/far.txt").display().to_string();
    let new = base.join("out/new.txt").display().to_string();
    let mut session = file_session(&base.join("ws"));
    edit(&mut session, "in.txt");
    let inside = session.active();
    type_an_edit(&mut session);

    for (line, expected) in [
        (format!("e {far}"), "the path is outside the worktree"),
        ("e ../out/far.txt".to_owned(), "cannot open: "),
        (
            "e link".to_owned(),
            "the file target is not confined to the worktree",
        ),
        (format!("w {new}"), "the path is outside the worktree"),
        ("w ../out/new.txt".to_owned(), "cannot save: "),
        (
            "w! link".to_owned(),
            "the file target is not confined to the worktree",
        ),
    ] {
        run_command(&mut session, &line);
        run_files(&mut session);
        assert!(
            message(&session).contains(expected),
            "{line}: {}",
            message(&session)
        );
        assert_eq!(session.active(), inside, "{line}");
    }
    assert_eq!(disk(&base, "out/far.txt"), "far\n");
    assert!(!base.join("out/new.txt").exists());
}

#[test]
fn a_definition_outside_the_root_opens_only_with_the_reach() {
    let base = layout("files-jump");
    let far = base.join("out/far.txt");
    let position = PendingPosition::Document(kvim_language::DocumentPosition::new(0, 2));

    let mut session = reaching(&base);
    edit(&mut session, "in.txt");
    let _ = session.open_at(far.clone(), position);
    run_files(&mut session);
    assert_eq!(session.active_buffer().path(), Some(far.as_path()));

    let mut session = file_session(&base.join("ws"));
    edit(&mut session, "in.txt");
    let _ = session.open_at(far.clone(), position);
    assert!(session.take_file_request().is_none());
    assert_eq!(
        message(&session),
        format!(
            "cannot open: the path is outside the worktree ({})",
            far.display()
        )
    );
}

/// The winbar and the buffer list shorten the home directory, and a directory
/// that only starts with the same text stays complete.
#[test]
fn an_outside_file_below_the_home_directory_shows_a_tilde() {
    let base = layout("files-tilde");
    base.dir("home/notes");
    base.dir("home2");
    base.write("home/notes/todo.txt", "todo\n");
    base.write("home2/other.txt", "other\n");
    let mut session = reaching(&base).with_home_directory(base.join("home"));

    edit(&mut session, "../home/notes/todo.txt");
    let frame = frame_text(&session);
    assert!(frame.contains(" ~/notes/todo.txt"), "{frame}");

    edit(&mut session, "../home2/other.txt");
    let frame = frame_text(&session);
    assert!(frame.contains("home2/other.txt"), "{frame}");
    assert!(!frame.contains("~2"), "{frame}");

    // The query matches the directory as the row shows it. The terminal is
    // wide enough that no row cuts a directory.
    session
        .set_area(Rect::new(0, 0, 200, 24))
        .expect("the area holds cells");
    let _ = session.apply_command(Command::OpenBufferPicker, None, None, Duration::ZERO);
    type_keys(&mut session, "~/notes");
    let frame = frame_text(&session);
    assert!(frame.contains("todo.txt  ~/notes"), "{frame}");
    assert!(!frame.contains("other.txt "), "{frame}");
}

/// A directory that is too long for its row loses its start, so the row still
/// tells where the file is.
#[test]
fn the_buffer_list_cuts_a_long_outside_directory_at_its_start() {
    let base = layout("files-long-directory");
    let deep = "out/a-directory-with-a-long-name/another-long-directory-name/the-end";
    base.dir(deep);
    base.write(&format!("{deep}/note.txt"), "note\n");
    let mut session = reaching(&base);
    session
        .set_area(Rect::new(0, 0, 120, 24))
        .expect("the area holds cells");
    edit(&mut session, &format!("../{deep}/note.txt"));

    let _ = session.apply_command(Command::OpenBufferPicker, None, None, Duration::ZERO);
    let frame = frame_text(&session);

    let row = frame
        .lines()
        .find(|line| line.contains("note.txt  "))
        .expect("the picker lists the file");
    let directory = row.split("note.txt  ").nth(1).expect("the row holds it");
    assert!(directory.starts_with('<'), "{row}");
    assert!(directory.contains("the-end"), "{row}");
}

/// A failed open names the path as the user typed it, as a failed save does.
#[test]
fn a_failed_open_names_the_typed_path() {
    let base = layout("files-typed");
    symlink("loop", base.join("out/loop")).expect("the test creates a link");
    base.dir("home");
    symlink("loop", base.join("home/loop")).expect("the test creates a link");
    let mut session = reaching(&base).with_home_directory(base.join("home"));

    for typed in ["../out/loop", "~/loop", "sub"] {
        run_command(&mut session, &format!("e {typed}"));
        run_files(&mut session);
        let shown = message(&session);
        assert!(
            shown.starts_with("cannot open: ") && shown.ends_with(&format!("({typed})")),
            "{typed}: {shown}"
        );
    }

    let mut session = file_session(&base.join("ws")).with_home_directory(base.join("home"));
    for typed in ["../out/far.txt", "~/loop"] {
        run_command(&mut session, &format!("e {typed}"));
        run_files(&mut session);
        let shown = message(&session);
        assert!(
            shown.starts_with("cannot open: ") && shown.ends_with(&format!("({typed})")),
            "{typed}: {shown}"
        );
    }
}

#[test]
fn an_outside_file_stays_out_of_the_workspace_lists() {
    let base = layout("files-lists");
    let mut session = reaching(&base);
    edit(&mut session, "in.txt");
    edit(&mut session, "../out/far.txt");

    let listed: Vec<PathBuf> = session
        .buffers
        .open_buffers(&session.env.root)
        .into_iter()
        .map(|buffer| buffer.path.as_path().to_path_buf())
        .collect();
    assert_eq!(listed, [Path::new("in.txt")]);
}

/// No server holds a document of an outside file that the user opened by
/// name, so neither a question nor a server format reaches one.
#[cfg(feature = "grammar-rust")]
#[test]
fn an_outside_source_file_asks_no_language_server() {
    let base = layout("files-language");
    base.write("ws/lib.rs", "fn a() {}\n");
    base.write("out/lib.rs", "fn b() {}\n");
    let mut session = reaching(&base);
    run_command(&mut session, "e ../out/lib.rs");
    let request = session.take_file_request().expect("the read is queued");
    let _ = session.apply_file_result(request.run());

    assert!(session.take_language_request().is_none());
    assert!(session.buffer_formatter(session.active()).is_none());
    type_keys(&mut session, " k");
    assert!(session.take_language_request().is_none());
    assert_eq!(message(&session), "no language server serves this buffer");
    type_an_edit(&mut session);
    assert!(session.take_language_request().is_none());
    run_command(&mut session, "w");
    let request = session
        .take_file_request()
        .expect("the write starts at once");
    let _ = session.apply_file_result(request.run());
    assert!(session.take_language_request().is_none());
    press_code(&mut session, KeyCode::Esc);

    run_command(&mut session, "e lib.rs");
    let request = session.take_file_request().expect("the read is queued");
    let _ = session.apply_file_result(request.run());
    assert!(session.buffer_formatter(session.active()).is_some());
    assert!(session.take_language_request().is_some());
}

#[test]
fn a_formatter_of_an_outside_file_runs_in_the_directory_of_that_file() {
    let base = layout("files-format-directory");
    let mut session = reaching(&base);
    let directory_of = |session: &Session| {
        let target = session
            .active_buffer()
            .target()
            .expect("the buffer holds its file");
        session.formatter_directory(target)
    };

    edit(&mut session, "sub/../in.txt");
    assert_eq!(directory_of(&session), session.env.root.as_path());

    // The workspace does not describe a file outside it.
    edit(&mut session, "../out/deep/../far.txt");
    assert_eq!(
        directory_of(&session),
        base.join("out")
            .canonicalize()
            .expect("the directory exists")
    );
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
            .contains(": the path is outside the worktree")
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

    // The list has no bound of its own, so it holds more buffers than the old
    // limit of 128.
    let remaining = BUFFERS_OPENED - session.buffers().len();
    for index in 0..remaining {
        let other = directory.write(&format!("other-{index}.rs"), "other\n");
        session.open_path(other);
        run_file_request(&mut session);
    }
    assert_eq!(session.buffers().len(), BUFFERS_OPENED);

    // The canonical display path reuses the buffer without a filesystem read,
    // even when the list is long.
    session.open_path(loaded_path);
    assert!(session.take_file_request().is_none());
    assert_eq!(session.active(), first);

    // A contained symbolic-link spelling also deduplicates after its read in a
    // long list, because publication checks identity before insertion.
    session.open_path(link);
    run_file_request(&mut session);
    assert_eq!(session.active(), first);
    assert_eq!(session.buffers().len(), BUFFERS_OPENED);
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
