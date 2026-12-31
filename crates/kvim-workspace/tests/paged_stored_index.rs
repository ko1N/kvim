//! The stored page index against real files.
#![allow(clippy::absolute_paths, missing_docs)]

use std::fs;
use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use kvim_core::{BufferGeneration, PAGE_BYTES, PageIndex, PageNumber};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, IndexOutcome, IndexRequest, PagedFile, page_index_path, read_page_index,
    write_page_index,
};
use tokio_util::sync::CancellationToken;

const NAME: &str = "large.log";

fn text_of(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let mut line = 0;
    while text.len() < bytes {
        text.push_str(&format!("line {line} \u{e9}\u{20ac}\u{1f600} text\n"));
        line += 1;
    }
    text
}

fn open(directory: &TempDir) -> Arc<PagedFile> {
    let root = Dir::open_ambient_dir(&directory.path, ambient_authority()).unwrap();
    Arc::new(PagedFile::open(&root, Path::new(NAME)).unwrap().0)
}

/// Runs the index pass and counts the pages that it read.
fn pass(file: &Arc<PagedFile>) -> (PageIndex, usize) {
    let mut index = PageIndex::new();
    let mut pages = 0;
    let request = IndexRequest {
        buffer: BufferId::new(1),
        generation: BufferGeneration::default(),
        file: Arc::clone(file),
        first: PageNumber::new(0),
    };
    let end = request.run(&CancellationToken::new(), |batch| {
        pages += batch.summaries.len();
        index.extend(batch.first, batch.summaries).unwrap();
        ControlFlow::Continue(())
    });
    assert!(matches!(end.outcome, IndexOutcome::Complete { .. }));
    (index, pages)
}

/// A file of three pages and its stored index.
fn stored(directory: &TempDir) -> (Arc<PagedFile>, PageIndex, PathBuf) {
    directory.write(NAME, &text_of(2 * PAGE_BYTES + 500));
    let file = open(directory);
    let (index, pages) = pass(&file);
    assert_eq!(pages, 3);
    let path = page_index_path(&directory.join("state"), &directory.join(NAME));
    write_page_index(&path, &file.identity().unwrap(), &index).unwrap();
    (file, index, path)
}

#[test]
fn a_second_open_of_an_unchanged_file_takes_the_stored_index() {
    let directory = TempDir::new("stored-index-hit");
    let (_, index, path) = stored(&directory);
    assert!(path.starts_with(directory.join("state").join("kvim/page-index")));

    // The second open needs no index pass: the stored index is the index.
    let reopened = open(&directory);
    assert_eq!(read_page_index(&path, &reopened), Some(index.clone()));

    // Only the owner reads the stored file and its directory.
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);

    // A new write replaces the stored file.
    write_page_index(&path, &reopened.identity().unwrap(), &index).unwrap();
    assert_eq!(read_page_index(&path, &reopened), Some(index));
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn a_changed_file_ignores_the_stored_index() {
    let directory = TempDir::new("stored-index-changed");
    let (file, index, path) = stored(&directory);
    let target = directory.join(NAME);
    let original = fs::read(&target).unwrap();
    let identity = file.identity().unwrap();
    let restore_time = |time| {
        let file = fs::OpenOptions::new().write(true).open(&target).unwrap();
        file.set_modified(time).unwrap();
    };

    // The file grows.
    let mut grown = original.clone();
    grown.extend_from_slice(b"more\n");
    fs::write(&target, &grown).unwrap();
    assert_eq!(read_page_index(&path, &file), None);

    // The file has its old size and another time.
    fs::write(&target, &original).unwrap();
    restore_time(identity.modified.unwrap() + Duration::from_secs(3));
    assert_eq!(read_page_index(&path, &file), None);

    // The last page changed, and a program restored the size and the time.
    let mut changed = original.clone();
    let last = changed.len() - 2;
    changed[last] = b'X';
    fs::write(&target, &changed).unwrap();
    restore_time(identity.modified.unwrap());
    assert_eq!(file.identity().unwrap(), identity);
    assert_eq!(read_page_index(&path, &file), None);

    // The old bytes with the old time are the old file again.
    fs::write(&target, &original).unwrap();
    restore_time(identity.modified.unwrap());
    assert_eq!(read_page_index(&path, &file), Some(index));

    // Another file took the path, with equal bytes and an equal time.
    let copy = directory.write("copy", "");
    fs::write(&copy, &original).unwrap();
    fs::rename(&copy, &target).unwrap();
    restore_time(identity.modified.unwrap());
    assert_eq!(read_page_index(&path, &open(&directory)), None);

    // An index that does not cover the file is not written.
    let partial = PageIndex::new();
    assert!(write_page_index(&path, &identity, &partial).is_err());
}

#[test]
fn a_damaged_stored_index_is_ignored() {
    let directory = TempDir::new("stored-index-damaged");
    let (file, index, path) = stored(&directory);
    let good = fs::read(&path).unwrap();
    assert_eq!(read_page_index(&path, &file), Some(index.clone()));

    let missing = path.with_extension("none");
    assert_eq!(read_page_index(&missing, &file), None);

    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), b"x"].concat(),
    ];
    // One changed bit in the magic, the version, a total, and the hash.
    for at in [0, 9, 70, good.len() - 1] {
        let mut flipped = good.clone();
        flipped[at] ^= 1;
        cases.push(flipped);
    }
    for (case, bytes) in cases.iter().enumerate() {
        fs::write(&path, bytes).unwrap();
        assert_eq!(read_page_index(&path, &file), None, "case {case}");
    }

    fs::write(&path, &good).unwrap();
    assert_eq!(read_page_index(&path, &file), Some(index));
}
