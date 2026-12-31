//! Tests for the change list of the session.

use std::sync::Arc;

use kvim_runtime::{ProcessOutput, WatchBatch, WatchEvent, WatchKind};
use kvim_terminal::KeyCode;
use kvim_workspace::{GitStatusRead, GitStatusRequest, PickerRequest, PreviewTarget};

use super::*;
use crate::session::glue::changes::{LAST_CHANGE_NOTE, NO_CHANGE_NOTE};
use crate::session::test_root;
use crate::session::test_support::*;

/// Publishes one Git status whose records are `records`.
pub(in crate::session) fn publish_git(session: &mut Session, records: &str) {
    let answered = |stdout: &[u8]| ProcessOutput {
        status_code: Some(0),
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
        truncated: false,
    };
    // The prefix, the empty driver and tracked listings, and the records.
    let mut read = GitStatusRead::Pending(GitStatusRequest::new(Arc::clone(&session.env.root)));
    for answer in [b"\n".as_slice(), b"", b"", records.as_bytes()] {
        let GitStatusRead::Pending(request) = read else {
            panic!("only the last command publishes one snapshot");
        };
        read = request
            .publish(&answered(answer))
            .expect("the command answered");
    }
    let _ = session.apply_git_result(Ok(read));
}

/// One ordinary record of `git status --porcelain=v2 -z`.
fn modified(path: &str) -> String {
    format!(
        "1 .M N... 100644 100644 100644 \
         78981922613b2afb6025042ff6bd878ac1994e85 \
         78981922613b2afb6025042ff6bd878ac1994e85 {path}\0"
    )
}

/// Returns the rows of the open picker, in the shown order.
fn picker_rows(session: &Session) -> Vec<String> {
    let picker = session
        .picker
        .open
        .as_ref()
        .expect("one picker is open")
        .picker();
    picker
        .matches()
        .iter()
        .filter_map(|index| picker.candidate(*index))
        .map(Candidate::row)
        .collect()
}

#[test]
fn the_change_list_shows_incoming_files_newest_first_and_then_the_commit_files() {
    let (directory, path, mut session) = opened_file("session-change-list", "main.rs", "a\nb\nc\n");
    directory.write("other.rs", "x\n");
    directory.write("new.rs", "n\n");
    publish_git(&mut session, &format!("{}? new.rs\0", modified("main.rs")));

    // The burst names the unloaded file first, so the change of the loaded
    // buffer, which its check records later, is the newest.
    std::fs::write(&path, "a\nb\nC\n").expect("the file is writable");
    burst(&mut session, &["other.rs", "main.rs"]);

    press(&mut session, ' ');
    type_keys(&mut session, "gc");
    assert_eq!(
        picker_rows(&session),
        ["● main.rs", "  other.rs", "□ new.rs"]
    );
    let Some(PickerRequest::Preview(key)) = session.take_picker_request() else {
        panic!("the selected row asks for its preview");
    };
    assert_eq!(key.target(), PreviewTarget::Match { line: 2 });
    assert!(key.path().ends_with("main.rs"));
}

#[test]
fn a_loaded_file_whose_changes_the_user_saw_stays_only_as_a_commit_file() {
    let (_directory, path, mut session) =
        opened_file("session-change-list-seen", "main.rs", "a\nb\n");
    std::fs::write(&path, "a\nB\n").expect("the file is writable");
    burst(&mut session, &["main.rs"]);
    assert_eq!(session.listed_changes().len(), 1);

    type_keys(&mut session, "]c");
    assert!(
        session.listed_changes().is_empty(),
        "a seen file without a Git state leaves the list"
    );

    publish_git(&mut session, &modified("main.rs"));
    let listed = session.listed_changes();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].file.incoming);
    assert_eq!(listed[0].git, Some(GitStatus::Modified));
}

#[test]
fn accepting_a_row_opens_the_file_without_a_buffer() {
    let (directory, _path, mut session) = opened_file("session-change-list-open", "main.rs", "a\n");
    directory.write("other.rs", "x\ny\n");
    burst(&mut session, &["other.rs"]);

    press(&mut session, ' ');
    type_keys(&mut session, "gc");
    assert_eq!(picker_rows(&session), ["  other.rs"]);
    press_code(&mut session, KeyCode::Enter);
    run_file_request(&mut session);
    assert!(
        session
            .active_buffer()
            .path()
            .is_some_and(|path| path.ends_with("other.rs"))
    );
    assert!(
        session.listed_changes().is_empty(),
        "the loaded file holds no incoming change"
    );
}

#[test]
fn a_step_past_the_last_change_names_the_next_file_and_a_second_step_opens_it() {
    let (directory, path, mut session) =
        opened_file("session-change-step", "main.rs", "a\nb\nc\nd\n");
    directory.write("other.rs", "x\ny\n");
    std::fs::write(&path, "A\nb\nc\nD\n").expect("the file is writable");
    burst(&mut session, &["other.rs", "main.rs"]);
    let named = format!("{LAST_CHANGE_NOTE}; ]c opens other.rs");

    // The cursor on line 0 saw the first change, so the step visits the last.
    type_keys(&mut session, "gg]c");
    assert_eq!(session.cursor().line().get(), 3);
    type_keys(&mut session, "k]c");
    assert_eq!(session.cursor().line().get(), 2, "no change follows");
    assert_eq!(message(&session), named);
    // A move between the two keys names the file again.
    type_keys(&mut session, "k]c");
    assert!(is_active(&session, "main.rs"));
    type_keys(&mut session, "]c");
    run_file_request(&mut session);
    assert!(is_active(&session, "other.rs"));
    assert_eq!(session.cursor().line().get(), 0);

    // The opened file left the list, and the first change of the visited
    // file is still unseen, so the step names it.
    type_keys(&mut session, "]c");
    assert_eq!(
        message(&session),
        format!("{NO_CHANGE_NOTE}; ]c opens main.rs")
    );
}

#[test]
fn a_step_before_the_first_change_names_the_previous_file() {
    let (directory, path, mut session) =
        opened_file("session-change-step-back", "main.rs", "a\nb\nc\nd\n");
    directory.write("older.rs", "x\n");
    std::fs::write(&path, "a\nB\nc\nD\n").expect("the file is writable");
    burst(&mut session, &["main.rs"]);
    burst(&mut session, &["older.rs"]);

    // The move to the last line saw its change, and the step visits the
    // change of line 1, so the buffer holds no change any more.
    type_keys(&mut session, "G[c");
    assert_eq!(session.cursor().line().get(), 1);
    type_keys(&mut session, "[c");
    // The unloaded file is the newest, so it stands before the buffer.
    assert_eq!(
        message(&session),
        format!("{NO_CHANGE_NOTE}; [c opens older.rs")
    );
    type_keys(&mut session, "[c");
    run_file_request(&mut session);
    assert!(is_active(&session, "older.rs"));
}

fn is_active(session: &Session, name: &str) -> bool {
    session
        .active_buffer()
        .path()
        .is_some_and(|path| path.ends_with(name))
}

/// Reports one burst of `events` below the root, in order.
fn burst_of(session: &mut Session, events: &[(&str, WatchKind)]) {
    let root = session.env.root.as_path().to_path_buf();
    let mut batch = WatchBatch::default();
    for (name, kind) in events {
        batch.push(
            &WatchEvent::new(test_root(root.clone()), root.join(name), *kind)
                .expect("the event lies below the session root"),
        );
    }
    let _ = session.apply_watch_batch(&batch);
}

#[test]
fn a_temporary_file_of_an_atomic_write_leaves_the_list_and_the_follow_count() {
    let (directory, _path, mut session) = opened_file("session-change-temp", "main.rs", "a\n");
    session.env.settings.changes.follow_opens_files = false;
    let _ = session.toggle_follow();
    let window = session.windows().focused_window();
    directory.write("other.rs", "x\n");

    // A writer such as `sed -i` creates its temporary file in one burst and
    // renames it over its target in the next one.
    burst_of(&mut session, &[(".other.rs.tmp", WatchKind::Created)]);
    burst_of(
        &mut session,
        &[
            (".other.rs.tmp", WatchKind::RenamedFrom),
            ("other.rs", WatchKind::RenamedTo),
        ],
    );
    // A file that existed before stays listed when it disappears.
    burst_of(&mut session, &[("gone.rs", WatchKind::Removed)]);

    assert_eq!(
        session.follow_label(),
        Some((window, "follow 2".to_owned())),
        "the temporary file counts no change"
    );
    press(&mut session, ' ');
    type_keys(&mut session, "gc");
    assert_eq!(picker_rows(&session), ["  gone.rs", "  other.rs"]);
}

#[test]
fn follow_opens_a_new_file_and_skips_a_temporary_file_gone_in_its_burst() {
    let (directory, _path, mut session) = opened_file("session-follow-new", "main.rs", "a\n");
    let _ = session.toggle_follow();
    directory.write("new.rs", "x\n");

    burst_of(&mut session, &[("new.rs", WatchKind::Created)]);
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
    assert!(is_active(&session, "new.rs"), "follow opens a new file");

    directory.write("other.rs", "x\n");
    burst_of(
        &mut session,
        &[
            (".other.rs.tmp", WatchKind::Created),
            (".other.rs.tmp", WatchKind::RenamedFrom),
            ("other.rs", WatchKind::RenamedTo),
        ],
    );
    while let Some(request) = session.take_file_request() {
        let _ = session.apply_file_result(request.run());
    }
    assert!(
        is_active(&session, "other.rs"),
        "follow opens the rename target"
    );
}
