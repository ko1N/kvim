//! The streamed save of a large buffer, against real files.
#![allow(clippy::absolute_paths, missing_docs)]

use std::fs;
use std::sync::Arc;

use kvim_core::{
    BufferGeneration, EditTransaction, PAGE_BYTES, PageNumber, TextBuffer, TextChange, VisibleText,
};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, DurableOutcome, FileBuffer, FilePath, FileRequest, FileResult, IndexRequest,
    LargeFile, LargeSave, LoadProgress, OpenRequest, OpenedFile, PagedFile, RecoveryLookup,
    SaveApplyOutcome, SaveError, SaveIntent, SaveRequest, SavedBuffer, WorkerPages, WriteNotice,
};
use tokio_util::sync::CancellationToken;

const NAME: &str = "large.log";

fn files() -> FileSettings {
    // Every file of these tests is above the threshold.
    FileSettings {
        large_file_bytes: 1024,
        ..FileSettings::default()
    }
}

fn text_of(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let mut line = 0;
    while text.len() < bytes {
        text.push_str(&format!("line {line} \u{e9}\u{20ac} text\n"));
        line += 1;
    }
    text
}

struct Opened {
    buffer: FileBuffer,
    large: LargeFile,
}

fn open(directory: &TempDir) -> Opened {
    let root = Arc::new(WorktreeRoot::open(&directory.path).unwrap());
    let opened = FileRequest::Open(OpenRequest {
        root,
        path: FilePath::Contained(WorktreeRelativePath::new(NAME).unwrap()),
        files: files(),
        state_directory: None,
        recovery: RecoveryLookup::Skip,
        progress: LoadProgress::default(),
    })
    .run();
    let FileResult::Opened { outcome, .. } = opened else {
        panic!("an open request returns an open result");
    };
    let OpenedFile {
        target,
        text,
        identity,
        large,
        ..
    } = outcome.unwrap();
    let large = *large.expect("the file is above the threshold");
    let mut text = text;
    let paged = text.paged_text_mut().unwrap();
    // The open reads one part of the index. The loop reads the other parts.
    while paged.is_loading() {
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
        if chunk.end.is_some() {
            paged.finish_load();
        }
    }
    // The tests read every page, as a worker does.
    let text = reading(&text, &large.file);
    Opened {
        buffer: FileBuffer::loaded(text, target, identity),
        large,
    }
}

/// Returns `text` with a source that reads each page of `file`.
fn reading(text: &TextBuffer, file: &Arc<PagedFile>) -> TextBuffer {
    let index = text.paged_text().unwrap().index().clone();
    text.with_page_source(Arc::new(WorkerPages::new(
        Arc::clone(file),
        index,
        None,
        CancellationToken::new(),
    )))
}

fn content(text: &TextBuffer) -> String {
    text.paged_text().unwrap().text().unwrap()
}

fn insert(buffer: &mut FileBuffer, at: usize, added: &str) {
    let at = buffer.text().char_position(at).unwrap();
    buffer
        .text_mut()
        .apply(EditTransaction::single(at, TextChange::insert(at, added)))
        .unwrap();
}

fn save(opened: &Opened, notice: &WriteNotice) -> DurableOutcome<SavedBuffer, SaveError> {
    let saved = FileRequest::Save(SaveRequest {
        buffer: BufferId::new(1),
        target: opened.buffer.target().unwrap().clone(),
        content: String::new(),
        revision: opened.buffer.text().revision(),
        expected: opened.buffer.identity(),
        intent: SaveIntent::Checked,
        snapshot: opened.buffer.text().clone(),
        large: Some(LargeSave {
            file: Arc::clone(&opened.large.file),
            view: vec![VisibleText {
                lines: 0..10,
                columns: 0..80,
            }],
            progress: LoadProgress::default(),
        }),
        files: files(),
        state_directory: None,
        notice: notice.clone(),
    })
    .run();
    let FileResult::Saved { outcome, .. } = saved else {
        panic!("a save request returns a save result");
    };
    outcome
}

fn committed(outcome: DurableOutcome<SavedBuffer, SaveError>) -> SavedBuffer {
    match outcome {
        DurableOutcome::Committed(saved) => saved,
        other => panic!("the save commits: {other:?}"),
    }
}

fn entries(directory: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&directory.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_save_streams_the_pieces_and_returns_the_index_of_the_new_file() {
    let directory = TempDir::new("paged-save");
    // The file is longer than one batch of the index, so a copy of pages and
    // the page buffer both cross a batch.
    let old = text_of(300 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    fs::write(&path, &old).unwrap();
    let mut opened = open(&directory);
    let middle = old.chars().count() / 2;
    insert(&mut opened.buffer, middle, "added in the middle\n");
    insert(&mut opened.buffer, 0, "added at the start\n");
    let expected = content(opened.buffer.text());
    assert_ne!(expected, old);

    let saved = committed(save(&opened, &WriteNotice::default()));
    assert!(
        fs::read_to_string(&path).unwrap() == expected,
        "the file differs"
    );
    assert_eq!(saved.bytes, expected.len() as u64);
    assert_eq!(entries(&directory), [NAME]);
    let large = saved.large.as_ref().expect("a large save returns its file");
    assert!(!large.in_place);
    // The old file is complete behind the rename, for the older undo steps.
    let mut first = vec![0; 64];
    opened
        .large
        .file
        .read_at(kvim_core::FileOffset::new(0), &mut first)
        .unwrap();
    assert_eq!(first, old.as_bytes()[..64]);
    // The index of the stream is the index of a pass over the new file.
    let again = open(&directory);
    let passed = again.buffer.text().paged_text().unwrap().index();
    assert!(&large.index == passed, "the indexes differ");
    // The pages of the view are resident.
    assert!(large.pages.holds(PageNumber::new(0)));
}

#[test]
fn undo_behind_a_save_reads_the_old_file() {
    let directory = TempDir::new("paged-save-undo");
    let old = text_of(5 * PAGE_BYTES);
    fs::write(directory.path.join(NAME), &old).unwrap();
    let mut opened = open(&directory);
    insert(&mut opened.buffer, 0, "added\n");
    let revision = opened.buffer.text().revision();
    let saved = committed(save(&opened, &WriteNotice::default()));
    let large = saved.large.as_ref().unwrap();

    let applied =
        opened
            .buffer
            .apply_large_save(saved.target.clone(), saved.identity, revision, large);
    assert_eq!(applied, SaveApplyOutcome::Current);
    assert!(!opened.buffer.is_modified());
    let new = reading(opened.buffer.text(), &large.file);
    assert_eq!(content(&new), format!("added\n{old}"));
    assert_eq!(new.paged_text().unwrap().pieces().len(), 1);

    assert!(opened.buffer.text_mut().undo().is_some());
    assert!(opened.buffer.is_modified());
    assert_eq!(content(opened.buffer.text()), old);
    assert!(opened.buffer.text_mut().redo().is_some());
    assert!(!opened.buffer.is_modified());
}

#[test]
fn a_stopped_save_removes_the_staged_file() {
    let directory = TempDir::new("paged-save-stop");
    let old = text_of(5 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    fs::write(&path, &old).unwrap();
    let mut opened = open(&directory);
    insert(&mut opened.buffer, 0, "added\n");
    let notice = WriteNotice::default();
    notice.stop();

    let outcome = save(&opened, &notice);
    assert!(matches!(
        outcome,
        DurableOutcome::Unchanged(SaveError::Stopped)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    assert_eq!(entries(&directory), [NAME]);
}

#[test]
fn a_shorter_file_fails_the_save_and_removes_the_staged_file() {
    let directory = TempDir::new("paged-save-short");
    let old = text_of(5 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    fs::write(&path, &old).unwrap();
    let mut opened = open(&directory);
    insert(&mut opened.buffer, 0, "added\n");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(PAGE_BYTES as u64)
        .unwrap();

    // `:w!` passes the check of the path, and the stream finds the short file.
    let saved = FileRequest::Save(SaveRequest {
        buffer: BufferId::new(1),
        target: opened.buffer.target().unwrap().clone(),
        content: String::new(),
        revision: opened.buffer.text().revision(),
        expected: opened.buffer.identity(),
        intent: SaveIntent::Force,
        snapshot: opened.buffer.text().clone(),
        large: Some(LargeSave {
            file: Arc::clone(&opened.large.file),
            view: Vec::new(),
            progress: LoadProgress::default(),
        }),
        files: files(),
        state_directory: None,
        notice: WriteNotice::default(),
    })
    .run();
    let FileResult::Saved { outcome, .. } = saved else {
        panic!("a save request returns a save result");
    };
    assert!(matches!(
        outcome,
        DurableOutcome::Unchanged(SaveError::Write(_))
    ));
    assert_eq!(fs::metadata(&path).unwrap().len(), PAGE_BYTES as u64);
    assert_eq!(entries(&directory), [NAME]);
}

#[test]
fn a_file_with_a_second_name_is_written_in_place_from_the_staged_copy() {
    let directory = TempDir::new("paged-save-link");
    let old = text_of(5 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    let link = directory.path.join("second.log");
    fs::write(&path, &old).unwrap();
    fs::hard_link(&path, &link).unwrap();
    let mut opened = open(&directory);
    let middle = old.chars().count() / 2;
    insert(&mut opened.buffer, middle, "added\n");
    let expected = content(opened.buffer.text());
    let revision = opened.buffer.text().revision();

    let saved = committed(save(&opened, &WriteNotice::default()));
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert_eq!(fs::read_to_string(&link).unwrap(), expected);
    assert_eq!(entries(&directory), [NAME, "second.log"]);
    let large = saved.large.as_ref().unwrap();
    assert!(large.in_place);

    // The old bytes are gone, so no undo step reads them.
    opened
        .buffer
        .apply_large_save(saved.target.clone(), saved.identity, revision, large);
    assert!(opened.buffer.text_mut().undo().is_none());
    let new = reading(opened.buffer.text(), &large.file);
    assert_eq!(content(&new), expected);
}

#[test]
fn a_save_of_no_line_writes_an_empty_file() {
    let directory = TempDir::new("paged-save-empty");
    let old = text_of(2 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    fs::write(&path, &old).unwrap();
    let mut opened = open(&directory);
    let start = opened.buffer.text().char_position(0).unwrap();
    let end = opened
        .buffer
        .text()
        .char_position(old.chars().count() - 1)
        .unwrap();
    let range = kvim_core::CharRange::new(start, end).unwrap();
    opened
        .buffer
        .text_mut()
        .apply(EditTransaction::removing_every_line(start, range))
        .unwrap();

    let saved = committed(save(&opened, &WriteNotice::default()));
    assert_eq!(fs::read(&path).unwrap(), b"");
    assert_eq!(saved.large.unwrap().index.page_count(), 0);
}

#[test]
fn a_save_writes_the_undo_file_and_the_next_open_reads_it() {
    let directory = TempDir::new("paged-save-undo-file");
    let state = directory.path.join("state");
    let old = text_of(5 * PAGE_BYTES);
    let path = directory.path.join(NAME);
    fs::write(&path, &old).unwrap();
    let mut opened = open(&directory);
    insert(&mut opened.buffer, 0, "added\n");
    let settings = FileSettings {
        undo_file: true,
        ..files()
    };
    let saved = FileRequest::Save(SaveRequest {
        buffer: BufferId::new(1),
        target: opened.buffer.target().unwrap().clone(),
        content: String::new(),
        revision: opened.buffer.text().revision(),
        expected: opened.buffer.identity(),
        intent: SaveIntent::Checked,
        snapshot: opened.buffer.text().clone(),
        large: Some(LargeSave {
            file: Arc::clone(&opened.large.file),
            view: Vec::new(),
            progress: LoadProgress::default(),
        }),
        files: settings,
        state_directory: Some(state.clone()),
        notice: WriteNotice::default(),
    })
    .run();
    let FileResult::Saved { outcome, .. } = saved else {
        panic!("a save request returns a save result");
    };
    assert!(committed(outcome).undo_warning.is_none());

    let root = Arc::new(WorktreeRoot::open(&directory.path).unwrap());
    let again = FileRequest::Open(OpenRequest {
        root,
        path: FilePath::Contained(WorktreeRelativePath::new(NAME).unwrap()),
        files: settings,
        state_directory: Some(state),
        recovery: RecoveryLookup::Skip,
        progress: LoadProgress::default(),
    })
    .run();
    let FileResult::Opened { outcome, .. } = again else {
        panic!("an open request returns an open result");
    };
    let mut again = outcome.unwrap();
    assert!(!again.text.is_modified());
    // The first page is resident, and the step reads no other one.
    assert!(again.text.undo().is_some());
    let first = again.text.line_index(0).unwrap();
    assert_eq!(
        again.text.line_text(first).unwrap(),
        "line 0 \u{e9}\u{20ac} text"
    );
    assert!(again.text.is_modified());
}
