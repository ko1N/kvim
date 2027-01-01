//! Session tests for the recovery record of a large file: its checkpoints,
//! its restore over the same file and over a changed file, and the refusal
//! without the file (D-046).

use std::path::{Path, PathBuf};

use ratatui::layout::Rect;
use tokio_util::sync::CancellationToken;

use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};
use kvim_settings::EditorSettings;
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    DurableOutcome, RecoveredChange, RecoveryBaseline, RecoveryRecord, write_recovery_record,
};

use super::super::large_file::tests::{numbered, run_large_work};
use crate::changes::ChangeKind;
use crate::session::recovery::{RecoveryDecision, RecoveryRefused, RecoveryStatus};
use crate::session::test_support::*;
use crate::session::{Session, test_root};

/// Opens `path` as a large file in a session that keeps recovery records.
fn large_session(directory: &TempDir, path: &Path) -> Session {
    let mut settings = EditorSettings::default();
    settings.files.large_file_bytes = 1024;
    let mut session = Session::new_with_registry_and_presentation(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
        kvim_input::Registry::first_release(),
        crate::embed::EditorPresentation::default()
            .recovery_question(crate::embed::SurfaceOwnership::HostOwned),
    )
    .with_state_directory(directory.join("state"));
    session.open_path(path.to_path_buf());
    run_file_request(&mut session);
    run_large_work(&mut session, usize::MAX);
    // The first key ends the long notice of the open.
    press_code(&mut session, KeyCode::Esc);
    session
}

fn large_file(name: &str) -> (TempDir, PathBuf) {
    let directory = TempDir::new(name);
    let path = directory.write("large.log", &numbered(2_000));
    (directory, path)
}

/// Edits the first and the fifth line, and takes the checkpoints.
fn edit_and_stop(directory: &TempDir, path: &Path) -> String {
    let mut session = large_session(directory, path);
    assert!(session.buffer().is_large());
    type_keys(&mut session, "dl");
    settle(&mut session);
    run_recovery_work(&mut session);
    type_keys(&mut session, "4jiA");
    press_code(&mut session, KeyCode::Esc);
    settle(&mut session);
    run_recovery_work(&mut session);
    let record = read_record(directory, &session);
    assert!(record.is_large());
    assert_eq!(record.changes().len(), 2, "{:?}", record.changes());
    session
        .buffer()
        .text()
        .expect("a test reads the whole text")
}

/// Runs the far commands and the page reads that wait, as the driver does.
fn settle(session: &mut Session) {
    while let Some(job) = session.take_far_command_job() {
        let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
        run_large_work(session, usize::MAX);
        let _ = session.run_held_input();
    }
    run_large_work(session, usize::MAX);
}

fn read_record(directory: &TempDir, session: &Session) -> RecoveryRecord {
    let target = session.active_buffer().target().expect("a target").clone();
    kvim_workspace::read_recovery_record(&record_path_of(directory, session), &target)
        .expect("the record is valid")
}

fn restore(session: &mut Session) {
    let identity = session.pending_recovery().expect("the record is listed");
    session
        .decide_recovery(&identity, RecoveryDecision::Restore)
        .expect("the candidate is listed");
    run_recovery_work(session);
    settle(session);
    run_recovery_work(session);
}

fn conflicts(session: &Session) -> Vec<(usize, usize)> {
    session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .iter()
        .filter(|range| range.kind() == ChangeKind::Conflict)
        .map(|range| (range.first(), range.end()))
        .collect()
}

#[test]
fn a_stopped_session_restores_every_change_of_a_large_file() {
    let (directory, path) = large_file("session-large-restore");
    let edited = edit_and_stop(&directory, &path);

    let mut session = large_session(&directory, &path);
    assert_eq!(session.recovery_candidates()[0].1, RecoveryStatus::Current);
    restore(&mut session);
    assert_eq!(session.buffer().text().as_deref(), Ok(edited.as_str()));
    assert!(session.buffer().is_modified());
    assert!(conflicts(&session).is_empty());
    assert!(
        message(&session).contains("were restored"),
        "{}",
        message(&session)
    );

    // The restore is one undo step.
    press(&mut session, 'u');
    settle(&mut session);
    assert_eq!(
        session.buffer().text().as_deref(),
        Ok(numbered(2_000).as_str())
    );
}

#[test]
fn a_restore_over_a_changed_large_file_keeps_the_lines_of_the_user_as_conflicts() {
    let (directory, path) = large_file("session-large-conflict");
    edit_and_stop(&directory, &path);
    let changed = numbered(2_000).replacen("000000000", "X00000000", 1);
    std::fs::write(&path, changed).expect("the test changes the file");

    let mut session = large_session(&directory, &path);
    assert_eq!(
        session.recovery_candidates()[0].1,
        RecoveryStatus::FileChanged
    );
    restore(&mut session);
    let text = session
        .buffer()
        .text()
        .expect("a test reads the whole text");
    let lines: Vec<&str> = text.lines().take(5).collect();
    // The first change removed a "0" where the file holds an "X" now, so the
    // line keeps the text of the user over the changed file text.
    assert_eq!(
        lines,
        [
            "00000000",
            "000000001",
            "000000002",
            "000000003",
            "A000000004"
        ]
    );
    assert_eq!(conflicts(&session), [(0, 1)]);
    assert!(
        message(&session).contains("conflicts"),
        "{}",
        message(&session)
    );
}

#[test]
fn a_large_record_without_its_file_refuses_the_restore_and_stays() {
    let directory = TempDir::new("session-large-gone");
    let path = directory.write("large.log", "small\n");
    let first = large_session(&directory, &path);
    let target = first.active_buffer().target().expect("a target").clone();
    let record_path = record_path_of(&directory, &first);
    drop(first);
    let revision = BufferRevision::new(
        BufferGeneration::from_number(1),
        BufferVersion::from_number(2),
    );
    let baseline = RecoveryBaseline::Large {
        len_bytes: 20_000,
        device: 1,
        inode: 2,
        first_page: 3,
    };
    let changes = vec![RecoveredChange::new(revision, 0, "0".into(), "A".into())];
    let record = RecoveryRecord::large(&target, baseline, revision, changes).expect("UTF-8");
    assert!(matches!(
        write_recovery_record(&record_path, &record),
        DurableOutcome::Committed(())
    ));
    std::fs::remove_file(&path).expect("the test removes the file");

    let mut session = large_session(&directory, &path);
    let identity = session.pending_recovery().expect("the record is listed");
    assert_eq!(session.recovery_candidates()[0].1, RecoveryStatus::FileGone);
    assert_eq!(
        refusal(&mut session, &identity, RecoveryDecision::Restore),
        RecoveryRefused::BaselineChanged
    );
    assert!(record_path.is_file(), "the record stays");
    assert!(
        session
            .buffer()
            .text()
            .is_ok_and(|text| text.is_empty() || text == "\n")
    );
}
