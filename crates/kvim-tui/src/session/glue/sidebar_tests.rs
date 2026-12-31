//! Tests for the file tree of the session.

use std::path::Path;

use kvim_path::WorktreeRelativePath;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_ui::SidebarSide;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferPathUpdate, DurableOutcome, FileOperation, MutationOutcome, Overwrite, RecoveryBaseline,
    WorkspaceResult,
};

use super::*;
use crate::session::test_support::*;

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
