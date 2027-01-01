use std::fs;
use std::path::Path;

use std::sync::Arc;

use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;

use super::*;
use crate::durable::{FailurePoint, RecoveryAction, inject_failure};
use crate::file;
use crate::temp::TempDir;
use crate::{DurableOutcome, Protection};

fn target(directory: &TempDir, name: &str) -> FileTarget {
    let root = Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"));
    let path = directory.join(name);
    let relative = WorktreeRelativePath::new(
        path.strip_prefix(&directory.path)
            .expect("the target is contained"),
    )
    .expect("the target is relative");
    file::load(&root, &relative, &FileSettings::default())
        .expect("a missing target loads")
        .target
}

fn record(target: &FileTarget) -> RecoveryRecord {
    RecoveryRecord::new(
        target,
        RecoveryBaseline::saved("saved\n"),
        BufferRevision::new(
            BufferGeneration::from_number(3),
            BufferVersion::from_number(7),
        ),
        "recovered\n".to_owned(),
    )
    .expect("the recovery text fits")
}

#[test]
fn recovery_record_round_trip_is_complete() {
    let directory = TempDir::new("recovery-round-trip");
    let target = target(&directory, "main.rs");
    let record = record(&target);

    assert_eq!(
        RecoveryRecord::decode(&record.encode(), &target),
        Some(record)
    );
}

#[test]
fn malformed_and_truncated_records_are_ignored() {
    let directory = TempDir::new("recovery-malformed");
    let target = target(&directory, "main.rs");
    let record = record(&target);
    let encoded = record.encode();

    assert!(RecoveryRecord::decode(&[], &target).is_none());
    assert!(RecoveryRecord::decode(&encoded[..encoded.len() - 1], &target).is_none());
    let mut malformed = encoded;
    malformed[0] = b'X';
    assert!(RecoveryRecord::decode(&malformed, &target).is_none());
}

#[test]
fn target_mismatch_rejects_a_hash_collision_path() {
    let directory = TempDir::new("recovery-target-mismatch");
    let first = target(&directory, "first.rs");
    let second = target(&directory, "second.rs");
    let record = record(&first);

    assert!(
        RecoveryRecord::decode(&record.encode(), &second).is_none(),
        "the complete target prevents a colliding filename from selecting this record"
    );
}

#[test]
fn missing_baseline_round_trips() {
    let directory = TempDir::new("recovery-missing-baseline");
    let target = target(&directory, "main.rs");
    let record = RecoveryRecord::new(
        &target,
        RecoveryBaseline::Missing,
        BufferRevision::new(
            BufferGeneration::from_number(0),
            BufferVersion::from_number(1),
        ),
        "new\n".to_owned(),
    )
    .expect("the text fits");

    assert!(matches!(
        RecoveryRecord::decode(&record.encode(), &target)
            .expect("the record is valid")
            .baseline(),
        RecoveryBaseline::Missing
    ));
}

#[test]
fn changed_baseline_does_not_match_current_disk_text() {
    let baseline = RecoveryBaseline::saved("saved\n");
    assert!(baseline.matches_disk(Some("saved\n")));
    assert!(!baseline.matches_disk(Some("changed\n")));
    assert!(!baseline.matches_disk(None));
    assert!(!RecoveryBaseline::Missing.matches_disk(Some("new\n")));
    assert!(RecoveryBaseline::Missing.matches_disk(None));
}

#[test]
fn recovery_write_cleanup_failure_is_indeterminate() {
    let directory = TempDir::new("recovery-write-cleanup");
    let target = target(&directory, "main.rs");
    let path = directory.join("state/kvim/recovery/main.kvr");

    inject_failure(FailurePoint::RecoveryWriteAndCleanup);
    let outcome = write_recovery_record(&path, &record(&target));

    let DurableOutcome::Indeterminate(report) = outcome else {
        panic!("a failed temporary cleanup cannot prove the durable state is unchanged");
    };
    assert!(matches!(report.primary(), RecoveryError::Write(_)));
    assert_eq!(report.recovery_failures().len(), 1);
    let cleanup = &report.recovery_failures()[0];
    assert_eq!(cleanup.action(), RecoveryAction::RemoveTemporary);
    assert_eq!(cleanup.path().parent(), path.parent());
    assert!(
        report
            .affected_paths()
            .iter()
            .any(|path| path == cleanup.path()),
        "the indeterminate report names the temporary path that cleanup could not remove"
    );
}

#[test]
fn recovery_rename_cleanup_failure_is_indeterminate() {
    let directory = TempDir::new("recovery-rename-cleanup");
    let target = target(&directory, "main.rs");
    let path = directory.join("state/kvim/recovery/main.kvr");

    inject_failure(FailurePoint::RecoveryRenameAndCleanup);
    let outcome = write_recovery_record(&path, &record(&target));

    let DurableOutcome::Indeterminate(report) = outcome else {
        panic!("a failed temporary cleanup cannot prove the durable state is unchanged");
    };
    assert!(matches!(report.primary(), RecoveryError::Replace(_)));
    assert_eq!(report.recovery_failures().len(), 1);
    let cleanup = &report.recovery_failures()[0];
    assert_eq!(cleanup.action(), RecoveryAction::RemoveTemporary);
    assert_eq!(cleanup.path().parent(), path.parent());
    assert!(
        report
            .affected_paths()
            .iter()
            .any(|path| path == cleanup.path())
    );
}

#[test]
fn interrupted_write_keeps_the_previous_record() {
    let directory = TempDir::new("recovery-interrupted-write");
    let target = target(&directory, "main.rs");
    let path = directory.join("state/kvim/recovery/main.kvr");
    let previous = record(&target);
    assert!(matches!(
        write_recovery_record(&path, &previous),
        DurableOutcome::Committed(())
    ));

    let replacement = RecoveryRecord::new(
        &target,
        RecoveryBaseline::Missing,
        BufferRevision::new(
            BufferGeneration::from_number(2),
            BufferVersion::from_number(8),
        ),
        "replacement\n".to_owned(),
    )
    .expect("the replacement fits");
    let temporary = path
        .parent()
        .expect("the recovery path has a parent")
        .join(".main.kvr.kvim-interrupted.tmp");
    fs::write(&temporary, replacement.encode()).expect("the temporary record writes");

    assert_eq!(
        read_recovery_record(&path, &target),
        Some(previous),
        "an interrupted temporary write does not replace the current record"
    );
    assert!(
        temporary.exists(),
        "the simulated interrupted temporary remains separate"
    );
}

#[test]
fn recovery_path_uses_the_injected_state_directory() {
    let directory = TempDir::new("recovery-path");
    let target = target(&directory, "main.rs");
    let path = recovery_record_path(Path::new("/state"), &target);
    assert!(path.starts_with("/state"));
    assert!(
        path.parent()
            .is_some_and(|parent| parent.ends_with("kvim/recovery"))
    );
    assert!(path.extension().is_some_and(|extension| extension == "kvr"));
}

fn checkpoint(target: &FileTarget, baseline: RecoveryBaseline, text: &str) -> RecoveryText {
    RecoveryText::new(target, baseline, &kvim_core::TextBuffer::from_text(text))
        .expect("the target is UTF-8 text")
}

fn committed(outcome: DurableOutcome<Protection, RecoveryError>) {
    assert!(matches!(
        outcome,
        DurableOutcome::Committed(Protection::Protected)
    ));
}

fn record_len(path: &Path) -> u64 {
    fs::metadata(path).expect("the record exists").len()
}

#[test]
fn one_edit_of_a_large_text_appends_its_change() {
    let directory = TempDir::new("recovery-append");
    let target = target(&directory, "main.rs");
    let state = directory.join("state");
    let handle = RecoveryHandle::new(state.clone(), target.as_path().to_path_buf());
    let path = recovery_record_path(&state, &target);
    let baseline = RecoveryBaseline::saved("saved\n");
    let line = "a line of a file at the large-file threshold\n";
    let text =
        line.repeat(usize::try_from(kvim_settings::LARGE_FILE_BYTES).expect("fits") / line.len());
    committed(handle.write(&checkpoint(&target, baseline.clone(), &text)));
    let first = record_len(&path);

    let mut edited = text.clone();
    edited.insert_str(text.len() / 2, "an edit\n");
    committed(handle.write(&checkpoint(&target, baseline.clone(), &edited)));
    let appended = record_len(&path) - first;
    assert!(
        appended < 128,
        "the record grows by the change, here {appended} bytes, not by the text"
    );
    let read = read_recovery_record(&path, &target).expect("the record is valid");
    assert_eq!((read.text(), read.baseline()), (edited.as_str(), &baseline));
}

#[test]
fn a_damaged_tail_keeps_the_changes_before_it() {
    let directory = TempDir::new("recovery-damaged-tail");
    let target = target(&directory, "main.rs");
    let state = directory.join("state");
    let handle = RecoveryHandle::new(state.clone(), target.as_path().to_path_buf());
    let path = recovery_record_path(&state, &target);
    let baseline = RecoveryBaseline::saved("saved\n");
    for text in ["one\n", "one\ntwo\n", "one\ntwo\nthree\n"] {
        committed(handle.write(&checkpoint(&target, baseline.clone(), text)));
    }
    let bytes = fs::read(&path).expect("the record reads");
    fs::write(&path, &bytes[..bytes.len() - 3]).expect("the record writes");
    let read = read_recovery_record(&path, &target).expect("the record is valid");
    assert_eq!(read.text(), "one\ntwo\n");
}

#[test]
fn a_failed_append_leaves_the_record_and_the_next_one_succeeds() {
    let directory = TempDir::new("recovery-failed-append");
    let target = target(&directory, "main.rs");
    let state = directory.join("state");
    let handle = RecoveryHandle::new(state.clone(), target.as_path().to_path_buf());
    let path = recovery_record_path(&state, &target);
    let baseline = RecoveryBaseline::saved("saved\n");
    committed(handle.write(&checkpoint(&target, baseline.clone(), "one\n")));

    inject_failure(FailurePoint::RecoveryWrite);
    assert!(matches!(
        handle.write(&checkpoint(&target, baseline.clone(), "one\ntwo\n")),
        DurableOutcome::Indeterminate(_)
    ));
    let read = read_recovery_record(&path, &target).expect("the record is valid");
    assert_eq!(read.text(), "one\n");
    committed(handle.write(&checkpoint(&target, baseline, "one\nthree\n")));
    let read = read_recovery_record(&path, &target).expect("the record is valid");
    assert_eq!(read.text(), "one\nthree\n");
}

#[test]
fn a_changed_baseline_starts_a_complete_record() {
    let directory = TempDir::new("recovery-changed-baseline");
    let target = target(&directory, "main.rs");
    let state = directory.join("state");
    let handle = RecoveryHandle::new(state.clone(), target.as_path().to_path_buf());
    let path = recovery_record_path(&state, &target);
    committed(handle.write(&checkpoint(
        &target,
        RecoveryBaseline::saved("a\n"),
        "a\nb\n",
    )));
    committed(handle.write(&checkpoint(
        &target,
        RecoveryBaseline::saved("a\n"),
        "a\nbc\n",
    )));

    let saved = RecoveryBaseline::saved("a\nbc\n");
    committed(handle.write(&checkpoint(&target, saved.clone(), "a\nbcd\n")));
    let read = read_recovery_record(&path, &target).expect("the record is valid");
    assert_eq!((read.text(), read.baseline()), ("a\nbcd\n", &saved));
    let complete = RecoveryRecord::new(&target, saved, read.revision(), "a\nbcd\n".to_owned())
        .expect("the target is UTF-8 text");
    assert_eq!(
        fs::read(&path).expect("the record reads"),
        complete.encode(),
        "the record holds no change of the old baseline"
    );
}

#[test]
fn a_version_two_record_is_listed_and_kept() {
    let directory = TempDir::new("recovery-version-two");
    let target = target(&directory, "main.rs");
    let state = directory.join("state");
    let path = recovery_record_path(&state, &target);
    let old = record(&target);
    let mut bytes = old.encode();
    bytes[8..12].copy_from_slice(&2_u32.to_le_bytes());
    fs::create_dir_all(path.parent().expect("the record has a directory"))
        .expect("the directory is writable");
    fs::write(&path, &bytes).expect("the record writes");

    let handle = RecoveryHandle::new(state, target.as_path().to_path_buf());
    let scan = handle.claim().expect("the lock files open");
    assert_eq!(scan.undecided.len(), 1);
    assert_eq!(scan.undecided[0].record(), &old);
    committed(handle.write(&checkpoint(&target, RecoveryBaseline::Missing, "own\n")));
    assert!(matches!(handle.delete(), DurableOutcome::Committed(())));
    assert_eq!(fs::read(&path).expect("the old record stays"), bytes);
}
