//! Tests for the commit marks of the session.

use ratatui::layout::Rect;

use kvim_settings::EditorSettings;
use kvim_workspace::GitHead;
use kvim_workspace::temp::TempDir;

use crate::session::test_root;

use super::*;
use crate::session::test_support::*;

/// Opens one new file of an unborn repository with the given settings.
fn unborn_file(label: &str, settings: EditorSettings) -> (TempDir, Session) {
    let directory = TempDir::new(label);
    let path = directory.write("main.rs", "one\n");
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    session.open_path(path);
    run_file_request(&mut session);
    session.set_commit_head(Some(&GitHead::Unborn));
    (directory, session)
}

#[test]
fn the_commit_marks_setting_turns_the_marks_off() {
    let (_on_directory, mut on) = unborn_file("session-commit-on", EditorSettings::default());
    assert!(
        on.take_commit_text_job().is_none(),
        "a new file needs no read"
    );
    assert!(on.visible().commit_marks.marks(on.active()).is_some());

    let mut settings = EditorSettings::default();
    settings.changes.commit_marks = false;
    let (_off_directory, mut off) = unborn_file("session-commit-off", settings);
    assert!(off.take_commit_text_job().is_none());
    assert!(off.take_commit_difference_job().is_none());
    assert!(off.visible().commit_marks.marks(off.active()).is_none());
}
