use std::sync::Arc;
use std::time::{Duration, SystemTime};

use kvim_path::{WorktreeRelativePath, WorktreeRoot};

use super::*;
use crate::BufferId;
use crate::file::LoadedFile;
use crate::temp::TempDir;

fn load_name(directory: &TempDir, name: &str) -> LoadedFile {
    let root = Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"));
    file::load(
        &root,
        &WorktreeRelativePath::new(name).expect("the name is relative"),
        &FileSettings::default(),
    )
    .expect("the path loads")
}

/// Returns the trigger of a clean buffer that holds the loaded text.
fn refresh(loaded: &LoadedFile, recorded: Option<FileIdentity>) -> ReloadTrigger {
    ReloadTrigger::Refresh {
        recorded,
        text: TextBuffer::from_text(&loaded.text),
    }
}

/// Checks one loaded file against its path, as one reload request does.
fn checked(loaded: &LoadedFile, trigger: ReloadTrigger) -> ReloadOutcome {
    let target = ReloadTarget {
        buffer: BufferId::new(1),
        target: loaded.target.clone(),
        trigger,
    };
    target
        .check(&FileSettings::default(), None)
        .expect("the check reads the path")
}

#[test]
fn a_new_file_that_is_not_saved_yet_is_unchanged() {
    let directory = TempDir::new("reload-new-file");
    let loaded = load_name(&directory, "new.rs");
    assert!(loaded.identity.is_none(), "the path holds no file");

    for trigger in [refresh(&loaded, None), ReloadTrigger::Compare(None)] {
        assert!(
            matches!(checked(&loaded, trigger.clone()), ReloadOutcome::Unchanged),
            "no file was recorded, and no file is there: {trigger:?}"
        );
    }
    assert!(
        matches!(
            checked(&loaded, ReloadTrigger::Read),
            ReloadOutcome::Missing
        ),
        "a read that the user asked for finds no text"
    );
}

#[test]
fn a_removed_file_is_missing_and_a_file_at_a_new_path_is_changed() {
    let directory = TempDir::new("reload-removed");
    let path = directory.file("gone.rs", "one\n");
    let loaded = load_name(&directory, "gone.rs");
    std::fs::remove_file(&path).expect("the file is removable");
    assert!(matches!(
        checked(&loaded, refresh(&loaded, loaded.identity)),
        ReloadOutcome::Missing
    ));

    let new = load_name(&directory, "new.rs");
    directory.file("new.rs", "one\n");
    assert!(matches!(
        checked(&new, ReloadTrigger::Compare(None)),
        ReloadOutcome::Conflict
    ));
    assert!(matches!(
        checked(&new, refresh(&new, None)),
        ReloadOutcome::Followed(_)
    ));
}

#[test]
fn a_replaced_file_with_an_equal_size_and_time_is_changed() {
    let directory = TempDir::new("reload-replaced");
    let path = directory.file("a.txt", "one\n");
    let other = directory.file("b.txt", "two\n");
    // Both files have one size and one time, as a copy that keeps the time
    // gives, and as two unpacked files can have.
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for file in [&path, &other] {
        std::fs::File::options()
            .write(true)
            .open(file)
            .and_then(|file| file.set_modified(time))
            .expect("the test file accepts a time");
    }
    let loaded = load_name(&directory, "a.txt");
    assert!(matches!(
        checked(&loaded, refresh(&loaded, loaded.identity)),
        ReloadOutcome::Unchanged
    ));

    std::fs::rename(&other, &path).expect("the file is renamable");

    assert!(matches!(
        checked(&loaded, ReloadTrigger::Compare(loaded.identity)),
        ReloadOutcome::Conflict
    ));
    let ReloadOutcome::Followed(change) = checked(&loaded, refresh(&loaded, loaded.identity))
    else {
        panic!("the check reads the file that took the path");
    };
    assert_eq!(change.file.file_content().unwrap(), "two\n");
}

#[test]
fn a_changed_file_of_a_clean_buffer_gives_the_hunks_and_one_transaction() {
    let directory = TempDir::new("reload-follow");
    directory.file("a.rs", "one\ntwo\nthree\n");
    let loaded = load_name(&directory, "a.rs");
    let mut buffer = TextBuffer::from_text(&loaded.text);
    directory.file("a.rs", "one\n2\nthree\nfour");

    let ReloadOutcome::Followed(change) = checked(&loaded, refresh(&loaded, loaded.identity))
    else {
        panic!("the clean buffer follows the file");
    };
    assert_eq!(
        change.difference.hunks().len(),
        2,
        "one changed and one added line"
    );
    assert_eq!(change.identity, loaded.target.identity().expect("readable"));
    let transaction = change
        .difference
        .transaction()
        .expect("the texts differ")
        .clone();
    buffer
        .apply(transaction)
        .expect("the transaction fits its snapshot");
    assert_eq!(buffer.to_string(), change.file.to_string());
    assert!(
        change.file.added_line_ending().is_some(),
        "the file lacks its last line ending"
    );
}

#[test]
fn a_changed_file_of_a_dirty_buffer_merges_into_its_snapshot() {
    let directory = TempDir::new("reload-merge");
    directory.file("a.rs", "one\ntwo\nthree\n");
    let loaded = load_name(&directory, "a.rs");
    let base = TextBuffer::from_text(&loaded.text);
    let mut buffer = TextBuffer::from_text("ONE\ntwo\nthree\n");
    directory.file("a.rs", "1\ntwo\nthree\nfour\n");

    let trigger = ReloadTrigger::Merge {
        recorded: loaded.identity,
        base,
        text: buffer.snapshot(),
    };
    let ReloadOutcome::Merged(change) = checked(&loaded, trigger) else {
        panic!("the dirty buffer merges the file");
    };
    assert_eq!(
        change.merge.conflicts().len(),
        1,
        "both changed the first line"
    );
    assert_eq!(
        change.merge.incoming().len(),
        1,
        "the added last line applies"
    );
    assert_eq!(change.identity, loaded.target.identity().expect("readable"));
    let transaction = change
        .merge
        .transaction()
        .expect("the file added a line")
        .clone();
    buffer
        .apply(transaction)
        .expect("the transaction fits its snapshot");
    assert_eq!(buffer.to_string(), "ONE\ntwo\nthree\nfour\n");
    assert_eq!(change.file.to_string(), "1\ntwo\nthree\nfour\n");
}

#[test]
fn a_file_whose_identity_differs_from_the_check_gives_no_result() {
    let directory = TempDir::new("reload-unsettled");
    directory.file("a.rs", "one\n");
    let loaded = load_name(&directory, "a.rs");
    directory.file("a.rs", "one\ntwo\n");
    let target = ReloadTarget {
        buffer: BufferId::new(1),
        target: loaded.target.clone(),
        trigger: refresh(&loaded, loaded.identity),
    };

    // The identity before the read names the old file, as when a writer
    // changed the file between the comparison and the read.
    let read = target
        .read_settled(loaded.identity, &FileSettings::default())
        .expect("the file reads");

    assert!(matches!(read, Settled::Changing));
}

#[test]
fn a_file_that_grew_above_the_threshold_opens_again_or_is_a_conflict() {
    let directory = TempDir::new("reload-above");
    directory.file("a.rs", "one\n");
    let loaded = load_name(&directory, "a.rs");
    directory.file("a.rs", "one\ntwo\nthree\n");
    let files = FileSettings {
        large_file_bytes: 8,
        ..FileSettings::default()
    };
    let check = |trigger| {
        ReloadTarget {
            buffer: BufferId::new(1),
            target: loaded.target.clone(),
            trigger,
        }
        .check(&files, None)
        .expect("the check reads the path")
    };

    // No line difference of a large file exists, so a clean buffer opens it.
    let ReloadOutcome::Loaded(opened) = check(refresh(&loaded, loaded.identity)) else {
        panic!("the clean buffer opens the large file");
    };
    assert!(opened.large.is_some());
    assert!(opened.text.is_large());

    // A merge reads the whole text, so unsaved changes keep the buffer.
    let text = TextBuffer::from_text("ONE\n");
    let merge = ReloadTrigger::Merge {
        recorded: loaded.identity,
        base: TextBuffer::from_text(&loaded.text),
        text,
    };
    assert!(matches!(check(merge), ReloadOutcome::Conflict));
}
