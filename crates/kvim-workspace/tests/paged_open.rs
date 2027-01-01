//! The open of a large file through the file lane, against real files.
#![allow(clippy::absolute_paths, missing_docs)]

use std::fs;
use std::sync::Arc;

use kvim_core::{BufferGeneration, PAGE_BYTES, PageNumber, TextBuffer};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, FilePath, FileRequest, FileResult, INDEX_BATCH_PAGES, IndexOutcome, IndexRequest,
    LoadProgress, OpenError, OpenRequest, OpenedFile, RecoveryLookup, page_index_path,
    write_page_index,
};
use tokio_util::sync::CancellationToken;

const NAME: &str = "large.log";

fn text_of(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let mut line = 0;
    while text.len() < bytes {
        text.push_str(&format!("line {line} \u{e9}\u{20ac} text\n"));
        line += 1;
    }
    text
}

fn open(directory: &TempDir, path: FilePath, state: bool) -> Result<OpenedFile, OpenError> {
    let root = Arc::new(WorktreeRoot::open(&directory.path).unwrap());
    let opened = FileRequest::Open(OpenRequest {
        root,
        path,
        // Every file of these tests is above the threshold.
        files: FileSettings {
            large_file_bytes: 1024,
            recovery_max_bytes: 1024,
            ..FileSettings::default()
        },
        state_directory: state.then(|| directory.path.join("state")),
        recovery: RecoveryLookup::Claim,
        progress: LoadProgress::default(),
    })
    .run();
    let FileResult::Opened { outcome, .. } = opened else {
        panic!("an open request returns an open result");
    };
    outcome
}

fn contained() -> FilePath {
    FilePath::Contained(WorktreeRelativePath::new(NAME).unwrap())
}

fn line(text: &TextBuffer, index: usize) -> String {
    text.line_text(text.line_index(index).unwrap()).unwrap()
}

#[test]
fn a_file_above_the_threshold_opens_with_the_paged_storage() {
    let directory = TempDir::new("paged-open");
    let content = text_of(3 * PAGE_BYTES);
    fs::write(directory.path.join(NAME), &content).unwrap();

    let opened = open(&directory, contained(), false).unwrap();
    let large = opened.large.expect("the file is above the threshold");
    assert!(opened.text.is_large());
    assert!(opened.recovery.is_none());
    assert_eq!(opened.identity.unwrap().len_bytes, content.len() as u64);
    // The file fits one chunk, so the open ends the load.
    assert!(matches!(large.end, Some(IndexOutcome::Complete { .. })));
    assert_eq!(large.read_bytes, content.len() as u64);
    assert_eq!(opened.text.line_count(), content.lines().count());
    // The pages of the first view are resident, and no other page is.
    assert_eq!(line(&opened.text, 0), "line 0 \u{e9}\u{20ac} text");
    assert!(large.pages.holds(PageNumber::new(1)));
    assert!(!large.pages.holds(PageNumber::new(2)));
    let last = opened
        .text
        .line_index(opened.text.line_count() - 1)
        .unwrap();
    assert!(opened.text.line_text(last).is_err());
}

#[test]
fn a_named_path_outside_the_root_opens_the_same_way() {
    let directory = TempDir::new("paged-open-root");
    let outside = TempDir::new("paged-open-outside");
    let content = text_of(PAGE_BYTES);
    let path = outside.path.join(NAME);
    fs::write(&path, &content).unwrap();

    let opened = open(&directory, FilePath::Named(path.clone()), false).unwrap();
    assert!(opened.large.is_some());
    assert_eq!(opened.target.as_path(), fs::canonicalize(path).unwrap());
    assert_eq!(line(&opened.text, 1), "line 1 \u{e9}\u{20ac} text");
}

#[test]
fn a_long_file_opens_with_its_first_chunk_and_the_pass_continues() {
    let directory = TempDir::new("paged-open-long");
    let content = text_of((INDEX_BATCH_PAGES + 3) * PAGE_BYTES);
    fs::write(directory.path.join(NAME), &content).unwrap();

    let opened = open(&directory, contained(), false).unwrap();
    let mut text = opened.text;
    let large = opened.large.unwrap();
    assert_eq!(large.end, None);
    assert_eq!(large.read_bytes, (INDEX_BATCH_PAGES * PAGE_BYTES) as u64);
    assert_eq!(large.total_bytes, content.len() as u64);
    let paged = text.paged_text_mut().unwrap();
    assert!(paged.is_loading());

    // The next chunk starts behind the first one and reaches the end.
    let chunk = IndexRequest {
        buffer: BufferId::new(1),
        generation: BufferGeneration::default(),
        file: Arc::clone(&large.file),
        first: PageNumber::new(paged.index().page_count()),
    }
    .run_chunk(&CancellationToken::new());
    for batch in chunk.batches {
        paged.extend_index(batch.first, batch.summaries).unwrap();
    }
    let end = chunk.end.expect("the second chunk reaches the end");
    assert!(matches!(end.outcome, IndexOutcome::Complete { .. }));
    paged.finish_load();
    assert_eq!(text.line_count(), content.lines().count());
    assert_eq!(text.len_bytes(), content.len());
}

#[test]
fn a_stored_index_ends_the_load_at_the_open() {
    let directory = TempDir::new("paged-open-stored");
    let content = text_of((INDEX_BATCH_PAGES + 3) * PAGE_BYTES);
    fs::write(directory.path.join(NAME), &content).unwrap();
    let first = open(&directory, contained(), true).unwrap();
    let large = first.large.unwrap();
    assert_eq!(large.end, None);

    // The owner of the buffer stores the complete index behind the load.
    let mut text = first.text;
    let paged = text.paged_text_mut().unwrap();
    let chunk = IndexRequest {
        buffer: BufferId::new(1),
        generation: BufferGeneration::default(),
        file: Arc::clone(&large.file),
        first: PageNumber::new(paged.index().page_count()),
    }
    .run_chunk(&CancellationToken::new());
    for batch in chunk.batches {
        paged.extend_index(batch.first, batch.summaries).unwrap();
    }
    let Some(IndexOutcome::Complete { identity }) = chunk.end.map(|end| end.outcome) else {
        panic!("the pass reaches the end");
    };
    let stored = page_index_path(&directory.path.join("state"), first.target.as_path());
    write_page_index(&stored, &identity, paged.index()).unwrap();

    let second = open(&directory, contained(), true).unwrap();
    let large = second.large.unwrap();
    assert!(matches!(large.end, Some(IndexOutcome::Complete { .. })));
    assert_eq!(second.text.line_count(), content.lines().count());
}

#[test]
fn a_file_that_is_not_text_opens_up_to_its_first_invalid_byte() {
    let directory = TempDir::new("paged-open-binary");
    let mut content = text_of(PAGE_BYTES).into_bytes();
    let valid = content.len();
    content.extend_from_slice(b"\xff\xfe rest\n");
    fs::write(directory.path.join(NAME), &content).unwrap();

    let opened = open(&directory, contained(), false).unwrap();
    let large = opened.large.unwrap();
    let Some(IndexOutcome::NotUtf8 { offset }) = large.end else {
        panic!("the pass ends at the invalid byte: {:?}", large.end);
    };
    assert_eq!(offset.get(), valid as u64);
    assert_eq!(large.read_bytes, valid as u64);
    assert!(!opened.text.paged_text().unwrap().is_loading());
}
