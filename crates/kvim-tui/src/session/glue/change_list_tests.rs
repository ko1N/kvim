//! Tests for the change list of the session.

use std::sync::Arc;

use kvim_runtime::{ProcessOutput, WatchBatch, WatchEvent, WatchKind};
use kvim_terminal::KeyCode;
use kvim_workspace::{GitStatusRead, GitStatusRequest, PickerRequest, PreviewTarget};

use crate::session::test_root;

use super::*;
use crate::session::test_support::*;

/// Reports one burst that names `names` below the root, in order, and runs
/// the reload check of the loaded buffers that it queued.
pub(in crate::session) fn burst(session: &mut Session, names: &[&str]) {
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
