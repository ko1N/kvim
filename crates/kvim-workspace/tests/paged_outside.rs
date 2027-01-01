//! The outside change of a large file, against real files.
#![allow(clippy::absolute_paths, missing_docs)]

use std::fs;
use std::io::Write as _;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use kvim_core::{BufferGeneration, PAGE_BYTES, PageIndex, PageNumber};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, FileIdentity, IndexRequest, LargeChange, LargeCheck, PageWant, PagedFile,
};
use tokio_util::sync::CancellationToken;

const NAME: &str = "large.log";

fn identity(directory: &Dir) -> Option<FileIdentity> {
    let metadata = directory.metadata(NAME).ok()?;
    Some(FileIdentity::from_metadata(&metadata))
}

/// Opens the file and returns the check of a clean buffer over it.
fn check_of(directory: &TempDir, bytes: usize) -> (Dir, LargeCheck) {
    fs::write(directory.path.join(NAME), "a line\n".repeat(bytes / 7)).unwrap();
    let root = Dir::open_ambient_dir(&directory.path, ambient_authority()).unwrap();
    let (file, recorded) = PagedFile::open(&root, Path::new(NAME)).unwrap();
    let file = Arc::new(file);
    let mut index = PageIndex::new();
    let request = IndexRequest {
        buffer: BufferId::new(1),
        generation: BufferGeneration::default(),
        file: Arc::clone(&file),
        first: PageNumber::new(0),
    };
    let _end = request.run(&CancellationToken::new(), |batch| {
        index.extend(batch.first, batch.summaries).unwrap();
        ControlFlow::Continue(())
    });
    let last = PageWant::of(&index, PageNumber::new(index.page_count() - 1));
    let check = LargeCheck {
        recorded: Some(recorded),
        file,
        last,
        modified: false,
    };
    (root, check)
}

fn write_at_start(directory: &TempDir, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(directory.path.join(NAME))
        .unwrap();
    file.write_all(bytes).unwrap();
}

#[test]
fn a_check_names_each_outside_change() {
    let directory = TempDir::new("paged-outside");
    let (root, check) = check_of(&directory, 2 * PAGE_BYTES + 700);
    assert_eq!(check.classify(identity(&root)), LargeChange::Unchanged);

    // More bytes behind the old ones are a growth.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(directory.path.join(NAME))
        .unwrap();
    file.write_all(b"more\n").unwrap();
    let grown = identity(&root).unwrap();
    assert_eq!(check.classify(Some(grown)), LargeChange::Grown(grown));

    // Other bytes in the old last page are no growth.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(directory.path.join(NAME))
        .unwrap();
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(2 * PAGE_BYTES as u64)).unwrap();
    file.write_all(b"X").unwrap();
    assert_eq!(check.classify(identity(&root)), LargeChange::InPlace);
}

#[test]
fn a_check_names_a_change_in_place_a_shorter_file_and_another_file() {
    let directory = TempDir::new("paged-outside-kinds");
    let (root, check) = check_of(&directory, 2 * PAGE_BYTES);
    write_at_start(&directory, b"other!\n");
    assert_eq!(check.classify(identity(&root)), LargeChange::InPlace);

    fs::OpenOptions::new()
        .write(true)
        .open(directory.path.join(NAME))
        .unwrap()
        .set_len(10)
        .unwrap();
    assert_eq!(check.classify(identity(&root)), LargeChange::Shrunk);
    // The read of the missing part is short, and no signal arrives.
    let last = check.last.unwrap();
    assert!(
        check
            .file
            .read_page(last.page, last.len, last.checksum)
            .is_err()
    );

    let next = directory.path.join("next.log");
    fs::write(&next, "another file\n").unwrap();
    fs::rename(&next, directory.path.join(NAME)).unwrap();
    assert_eq!(check.classify(identity(&root)), LargeChange::Replaced);

    fs::remove_file(directory.path.join(NAME)).unwrap();
    assert_eq!(check.classify(identity(&root)), LargeChange::Missing);
}
