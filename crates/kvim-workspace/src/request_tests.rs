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

/// Checks one loaded file against its path, as one reload request does.
fn checked(loaded: &LoadedFile, trigger: ReloadTrigger) -> ReloadOutcome {
    let target = ReloadTarget {
        buffer: BufferId::new(1),
        target: loaded.target.clone(),
        bytes_max: BufferBytesMax::new(FileSettings::default().max_file_bytes)
            .expect("the default bound is valid"),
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

    for trigger in [ReloadTrigger::Refresh(None), ReloadTrigger::Compare(None)] {
        assert!(
            matches!(checked(&loaded, trigger), ReloadOutcome::Unchanged),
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
        checked(&loaded, ReloadTrigger::Refresh(loaded.identity)),
        ReloadOutcome::Missing
    ));

    let new = load_name(&directory, "new.rs");
    directory.file("new.rs", "one\n");
    assert!(matches!(
        checked(&new, ReloadTrigger::Compare(None)),
        ReloadOutcome::Conflict
    ));
    assert!(matches!(
        checked(&new, ReloadTrigger::Refresh(None)),
        ReloadOutcome::Loaded(_)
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
        checked(&loaded, ReloadTrigger::Refresh(loaded.identity)),
        ReloadOutcome::Unchanged
    ));

    std::fs::rename(&other, &path).expect("the file is renamable");

    assert!(matches!(
        checked(&loaded, ReloadTrigger::Compare(loaded.identity)),
        ReloadOutcome::Conflict
    ));
    let ReloadOutcome::Loaded(reloaded) = checked(&loaded, ReloadTrigger::Refresh(loaded.identity))
    else {
        panic!("the check reads the file that took the path");
    };
    assert_eq!(reloaded.text.file_content(), "two\n");
}
