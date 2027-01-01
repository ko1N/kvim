use std::fs;
use std::sync::Arc;

use kvim_core::{BufferGeneration, BufferVersion, LineEnding, MemoryPages, PAGE_BYTES, PagedText};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;

use super::*;
use crate::durable::DurableOutcome;
use crate::file::{self, FileTarget};
use crate::temp::TempDir;
use crate::{
    Protection, RecoveryBaseline, RecoveryHandle, RecoveryRecord, RecoveryText,
    read_recovery_record, recovery_record_path,
};

fn target(directory: &TempDir) -> FileTarget {
    let root = Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"));
    let relative = WorktreeRelativePath::new("large.log").expect("the target is relative");
    file::load(&root, &relative, &FileSettings::default())
        .expect("a missing target loads")
        .target
}

fn baseline() -> RecoveryBaseline {
    RecoveryBaseline::Large {
        len_bytes: 1,
        device: 2,
        inode: 3,
        first_page: 4,
    }
}

/// Returns the paged buffer of `content`, completely loaded.
fn paged(content: &str) -> TextBuffer {
    let pages = MemoryPages::new(content.as_bytes());
    let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    text.finish_load();
    TextBuffer::paged(text)
}

fn content() -> String {
    "a line of a large file\n".repeat(3 * PAGE_BYTES / 23)
}

fn replace(text: &mut TextBuffer, start: usize, end: usize, inserted: &str) {
    let at = text.char_position(start).expect("the start exists");
    let range = CharRange::new(at, text.char_position(end).expect("the end exists"))
        .expect("the range ascends");
    text.apply(EditTransaction::single(
        at,
        TextChange::replace(range, inserted),
    ))
    .expect("the pages are in memory");
}

fn revision(version: u64) -> BufferRevision {
    BufferRevision::new(
        BufferGeneration::from_number(0),
        BufferVersion::from_number(version),
    )
}

fn committed(outcome: DurableOutcome<Protection, RecoveryError>) {
    assert!(matches!(
        outcome,
        DurableOutcome::Committed(Protection::Protected)
    ));
}

use super::super::RecoveryError;

#[test]
fn checkpoints_of_a_large_text_append_changes_that_replay_over_the_file() {
    let directory = TempDir::new("recovery-large");
    let target = target(&directory);
    let state = directory.join("state");
    let handle = RecoveryHandle::new(state.clone(), target.as_path().to_path_buf());
    let path = recovery_record_path(&state, &target);
    let base = paged(&content());
    let mut text = base.snapshot();

    replace(&mut text, 100_000, 100_004, "LINE");
    let checkpoint = RecoveryText::large(&target, baseline(), &text, &base).expect("UTF-8");
    committed(handle.write(&checkpoint));
    replace(&mut text, 5, 5, "new ");
    replace(&mut text, 5, 9, "");
    replace(&mut text, 0, 1, "A");
    let checkpoint = RecoveryText::large(&target, baseline(), &text, &base).expect("UTF-8");
    committed(handle.write(&checkpoint));
    let size = fs::metadata(&path).expect("the record exists").len();
    assert!(
        size < 512,
        "the record holds changes only, here {size} bytes"
    );

    let record = read_recovery_record(&path, &target).expect("the record is valid");
    assert!(record.is_large());
    assert_eq!(record.text(), "");
    let changes: Vec<_> = record
        .changes()
        .iter()
        .map(|change| (change.start(), change.removed(), change.inserted()))
        .collect();
    // The typed and the deleted word leave no change.
    assert_eq!(changes, [(100_000, "ile\n", "LINE"), (0, "a", "A")]);

    let mut restored = paged(&content()).snapshot();
    let replay = replay_large_changes(&mut restored, record.changes()).expect("in memory");
    assert_eq!((replay.applied, replay.conflicts.len()), (2, 0));
    assert_eq!(restored.text(), text.text());
}

#[test]
fn a_damaged_tail_of_a_large_record_keeps_the_changes_before_it() {
    let directory = TempDir::new("recovery-large-tail");
    let target = target(&directory);
    let changes = vec![
        RecoveredChange::new(revision(1), 0, "a".into(), "b".into()),
        RecoveredChange::new(revision(2), 1, " ".into(), "-".into()),
    ];
    let record =
        RecoveryRecord::large(&target, baseline(), revision(0), changes.clone()).expect("UTF-8");
    let bytes = record.encode();
    let read = RecoveryRecord::decode(&bytes[..bytes.len() - 3], &target).expect("valid");
    assert_eq!(read.changes(), &changes[..1]);
    assert_eq!(read.revision(), revision(1));
    let read = RecoveryRecord::decode(&bytes, &target).expect("valid");
    assert_eq!(
        (read.changes(), read.baseline()),
        (&changes[..], &baseline())
    );
}

#[test]
fn a_change_over_other_text_keeps_the_lines_of_the_user_as_a_conflict() {
    let mut text = TextBuffer::from_text("zero\none\ntwo\nthree\n");
    let changes = [
        // The file holds "one" here no longer.
        RecoveredChange::new(revision(1), 5, "uno".into(), "1\n1b".into()),
        // A later change above the conflict moves it down.
        RecoveredChange::new(revision(2), 0, "zero".into(), "0\n0b".into()),
    ];
    let replay = replay_large_changes(&mut text, &changes).expect("in memory");
    assert_eq!(text.to_string(), "0\n0b\n1\n1b\ntwo\nthree\n");
    assert_eq!(replay.applied, 2);
    let conflict = replay.conflicts[0];
    assert_eq!((conflict.buffer.start, conflict.buffer.end), (2, 4));
    assert_eq!((conflict.file.start, conflict.file.end), (1, 2));
}

#[test]
fn a_change_behind_the_end_of_the_file_replaces_its_last_line() {
    let mut text = TextBuffer::from_text("short\n");
    let changes = [RecoveredChange::new(
        revision(1),
        40,
        "x".into(),
        "tail".into(),
    )];
    let replay = replay_large_changes(&mut text, &changes).expect("in memory");
    assert_eq!(text.to_string(), "shorttail\n");
    assert_eq!(replay.conflicts.len(), 1);
    assert!(!replay.stopped);
}
