use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};

use super::*;
use crate::durable::inject_failure;
use crate::temp::TempDir;
use crate::{RecoveryBaseline, RecoveryText};

/// Names the state directory for the child process of the process test.
const CHILD_STATE: &str = "KVIM_TEST_LOCK_STATE";
const CHILD_HOLDS: &str = "child holds the name";

fn target() -> PathBuf {
    PathBuf::from("/work/main.rs")
}

fn record(text: &str) -> RecoveryRecord {
    RecoveryRecord {
        target: target(),
        baseline: RecoveryBaseline::Missing,
        revision: BufferRevision::new(
            BufferGeneration::from_number(0),
            BufferVersion::from_number(1),
        ),
        text: text.to_owned(),
        changes: Vec::new(),
    }
}

/// Returns the checkpoint of one session text.
fn checkpoint(text: &str) -> RecoveryText {
    RecoveryText {
        target: target(),
        baseline: RecoveryBaseline::Missing,
        text: TextBuffer::from_text(text),
        base: None,
    }
}

/// Writes a record at one name and gives it a distinct write time.
fn store(state: &Path, index: u16, text: &str) -> PathBuf {
    let path = record_name(state, &target(), index);
    assert!(matches!(
        write_recovery_record(&path, &record(text)),
        DurableOutcome::Committed(())
    ));
    let written = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(index) + 1);
    File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(written))
        .expect("the test sets the file time");
    path
}

fn claimed(state: &Path) -> (RecoveryHandle, RecoveryScan) {
    let handle = RecoveryHandle::new(state.to_path_buf(), target());
    let scan = handle.claim().expect("the lock files open");
    (handle, scan)
}

fn texts(scan: &RecoveryScan) -> Vec<&str> {
    scan.undecided
        .iter()
        .map(|listed| listed.record().text())
        .collect()
}

fn entries(state: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(state.join(RECOVERY_DIRECTORY))
        .expect("the recovery directory exists")
        .map(|entry| {
            let name = entry.expect("the directory is readable").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn a_session_takes_a_free_name_and_lists_the_others_newest_first() {
    let directory = TempDir::new("slot-names");
    let state = &directory.path;
    let older = store(state, 0, "older");
    store(state, 2, "newer");
    let damaged = record_name(state, &target(), 1);
    fs::write(&damaged, b"damaged").expect("the test writes its own file");

    let (handle, scan) = claimed(state);
    assert_eq!(texts(&scan), ["newer", "older"]);
    assert_eq!(scan.protection, Protection::Protected);
    assert!(!scan.open_elsewhere);
    // A damaged record counts as a free name, so it is the name of the session.
    assert!(matches!(
        handle.write(&checkpoint("own")),
        DurableOutcome::Committed(Protection::Protected)
    ));
    assert_eq!(
        read_name(&damaged, &target()).unwrap().unwrap().0.text(),
        "own\n"
    );
    assert_eq!(older, record_name(state, &target(), 0));

    // Only the held name keeps a lock file, and the release removes it.
    let locks = |state| {
        entries(state)
            .into_iter()
            .filter(|name| name.ends_with(".lock"))
            .count()
    };
    assert_eq!(locks(state), 1);
    handle.release();
    assert_eq!(locks(state), 0);
}

#[test]
fn a_file_has_588_names() {
    let directory = TempDir::new("slot-limit");
    let state = &directory.path;
    // Locks on the first 587 lock files stand for 587 running editors, so the
    // test needs no editor for each name.
    fs::create_dir_all(state.join(RECOVERY_DIRECTORY)).expect("the directory is created");
    let locked: Vec<fs::File> = (0..RECOVERY_NAMES_MAX - 1)
        .map(|index| {
            let lock = record_name(state, &target(), index).with_extension("lock");
            let file = fs::File::create(lock).expect("the lock file is created");
            file.lock().expect("the lock is free");
            file
        })
        .collect();

    // The last name is free, so one editor claims it and is protected.
    let (last, scan) = claimed(state);
    assert_eq!(scan.protection, Protection::Protected);
    assert!(
        entries(state).contains(&format!(
            "{}.lock",
            record_name(state, &target(), RECOVERY_NAMES_MAX - 1)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("the name is text")
        )),
        "the editor took the name with the highest index"
    );

    let (extra, scan) = claimed(state);
    assert_eq!(scan.protection, Protection::Unprotected);
    assert!(scan.open_elsewhere);
    assert!(matches!(
        extra.write(&checkpoint("lost")),
        DurableOutcome::Committed(Protection::Unprotected)
    ));
    assert!(!entries(state).iter().any(|name| name.ends_with(".kvr")));
    drop((locked, last));
}

#[test]
fn a_held_record_is_not_listed_and_refuses_a_decision() {
    let directory = TempDir::new("slot-held");
    let state = &directory.path;
    store(state, 0, "crashed");
    let (first, scan) = claimed(state);
    let (second, listed) = claimed(state);
    let crashed = listed.undecided[0].clone();
    assert_eq!(scan.undecided, listed.undecided);

    first.adopt(&crashed).expect("no editor holds the record");
    assert!(matches!(
        second.discard(&crashed),
        Err(RecoveryRefusal::Held)
    ));
    assert!(matches!(second.adopt(&crashed), Err(RecoveryRefusal::Held)));
    let (_third, scan) = claimed(state);
    assert!(scan.undecided.is_empty());
    assert!(scan.open_elsewhere);

    // The first session wrote nothing there, so its release keeps the record.
    assert!(matches!(first.delete(), DurableOutcome::Committed(())));
    first.release();
    second.discard(&crashed).expect("the lock is free again");
    assert!(matches!(
        second.discard(&crashed),
        Err(RecoveryRefusal::Gone)
    ));
}

#[test]
fn a_closing_session_is_no_other_editor() {
    let directory = TempDir::new("slot-closing");
    let (first, _) = claimed(&directory.path);
    first.close_soon();
    let (_second, scan) = claimed(&directory.path);
    assert!(!scan.open_elsewhere);
}

#[cfg(unix)]
#[test]
fn a_removed_lock_file_is_not_the_lock_of_its_path() {
    let directory = TempDir::new("slot-race");
    let (first, _) = claimed(&directory.path);
    let path = record_name(&directory.path, &target(), 0).with_extension("lock");
    // Another process opens the file before the holder removes it.
    let late = File::open(&path).expect("the holder created the lock file");
    first.release();
    late.try_lock().expect("the holder released the lock");
    assert!(!is_at(&late, &path));
    fs::write(&path, b"").expect("a later claim creates the file again");
    assert!(!is_at(&late, &path));
}

#[test]
fn a_file_system_without_locks_deletes_only_what_the_session_wrote() {
    let directory = TempDir::new("slot-lockless");
    let state = &directory.path;
    inject_failure(FailurePoint::RecoveryLock);
    let (handle, _) = claimed(state);
    // Another process without locks takes the same name.
    let other = store(state, 0, "other");

    assert!(matches!(handle.delete(), DurableOutcome::Committed(())));
    assert!(matches!(
        handle.write(&checkpoint("own")),
        DurableOutcome::Committed(Protection::Protected)
    ));
    assert_eq!(
        read_name(&other, &target()).unwrap().unwrap().0.text(),
        "other"
    );
    let own = record_name(state, &target(), 1);
    assert_eq!(
        read_name(&own, &target()).unwrap().unwrap().0.text(),
        "own\n"
    );
}

/// Claims a session without locks and adopts the crash record at one name.
fn adopted_without_locks(state: &Path) -> RecoveryHandle {
    store(state, 0, "crashed");
    let (handle, scan) = claimed(state);
    inject_failure(FailurePoint::RecoveryLock);
    handle
        .adopt(&scan.undecided[0])
        .expect("the record is listed");
    handle
}

fn records(state: &Path) -> Vec<String> {
    entries(state)
        .into_iter()
        .filter(|name| name.ends_with(".kvr"))
        .collect()
}

#[test]
fn a_restore_without_locks_keeps_the_name_of_the_record() {
    let directory = TempDir::new("slot-lockless-restore");
    let state = &directory.path;
    let handle = adopted_without_locks(state);

    assert!(matches!(
        handle.write(&checkpoint("restored")),
        DurableOutcome::Committed(Protection::Protected)
    ));
    assert_eq!(records(state).len(), 1);
    let path = record_name(state, &target(), 0);
    assert_eq!(
        read_name(&path, &target()).unwrap().unwrap().0.text(),
        "restored\n"
    );
}

#[test]
fn a_close_before_the_restore_keeps_the_adopted_record() {
    let directory = TempDir::new("slot-lockless-close");
    let state = &directory.path;
    let handle = adopted_without_locks(state);

    assert!(matches!(handle.delete(), DurableOutcome::Committed(())));
    handle.release();
    assert_eq!(records(state).len(), 1);
}

#[test]
fn a_move_keeps_the_order_of_the_records() {
    let directory = TempDir::new("slot-move");
    let state = &directory.path;
    store(state, 0, "older");
    store(state, 1, "newer");
    let (handle, _) = claimed(state);
    let moved = PathBuf::from("/work/moved.rs");

    let (pairs, failures) = handle.move_undecided(&target(), &moved);
    assert_eq!(pairs.len(), 2);
    assert!(failures.is_empty());
    let reopened = RecoveryHandle::new(state.clone(), moved);
    let scan = reopened.claim().expect("the lock files open");
    assert_eq!(texts(&scan), ["newer", "older"]);
}

/// The child of the process test. It runs only when that test starts it.
#[test]
#[ignore = "the process test runs it as a child"]
fn child_holds_a_name() {
    let Some(state) = std::env::var_os(CHILD_STATE) else {
        return;
    };
    let (_handle, _) = claimed(Path::new(&state));
    println!("{CHILD_HOLDS}");
    // The parent kills this process. A closed pipe ends it too.
    let _ = std::io::stdin().read(&mut [0]);
}

#[test]
fn a_lock_ends_with_its_process() {
    let directory = TempDir::new("slot-process");
    let mut child = Command::new(std::env::current_exe().expect("the test binary has a path"))
        .args([
            "--exact",
            "recovery::slot::tests::child_holds_a_name",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_STATE, &directory.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the test binary starts");
    eprintln!("step: wait until the child holds the name");
    let output = BufReader::new(child.stdout.take().expect("the output is piped"));
    assert!(
        output
            .lines()
            .any(|line| line.expect("the child writes text").contains(CHILD_HOLDS)),
        "the child ended before it held a name"
    );
    let (live, scan) = claimed(&directory.path);
    assert!(scan.open_elsewhere);
    drop(live);

    child.kill().expect("the child runs");
    child.wait().expect("the child ends");
    let (_after, scan) = claimed(&directory.path);
    assert!(!scan.open_elsewhere);
}

#[test]
fn a_repeated_claim_keeps_the_name_and_reports_no_other_editor() {
    let directory = TempDir::new("slot-repeat");
    let state = &directory.path;
    let (handle, _) = claimed(state);
    assert!(matches!(
        handle.write(&checkpoint("own")),
        DurableOutcome::Committed(Protection::Protected)
    ));
    store(state, 1, "older");

    let scan = handle.claim().expect("the lock files open");

    assert_eq!(texts(&scan), ["older"]);
    assert!(!scan.open_elsewhere);
    // The held name is still the name of this session.
    assert!(matches!(handle.delete(), DurableOutcome::Committed(())));
    assert!(!record_name(state, &target(), 0).exists());
}
