use super::super::reload::ReloadOrigin;
use super::*;
use crate::embed::EditorInstanceId;
use crate::embed::EditorOutbox;

fn pending() -> PendingFile {
    PendingFile::Reload {
        targets: Vec::new(),
        origin: ReloadOrigin::Watch,
    }
}

fn request() -> FileRequest {
    FileRequest::Reload(kvim_workspace::ReloadRequest {
        targets: Vec::new(),
        files: kvim_settings::FileSettings::default(),
        state_directory: None,
    })
}

fn slot() -> EventReservation {
    EditorOutbox::new(EditorInstanceId::allocate())
        .reserve()
        .expect("a fresh outbox has room")
}

#[test]
fn an_idle_activity_has_nothing_to_take() {
    let mut activity = FileActivity::default();
    assert!(!activity.is_busy());
    assert!(activity.take_request().is_none());
    assert!(activity.take_pending().is_none());
    assert!(activity.take_slot().is_none());
}

#[test]
fn a_queued_request_runs_once_the_event_loop_takes_it() {
    let mut activity = FileActivity::default();
    activity.queue(request(), pending());
    assert!(activity.is_queued() && activity.is_busy());
    assert!(activity.take_request().is_some());
    assert!(!activity.is_queued() && activity.is_busy());
    assert!(activity.take_request().is_none());
    assert!(activity.take_pending().is_some());
    assert!(!activity.is_busy());
}

#[test]
fn a_slot_survives_the_operation_until_it_is_taken() {
    let mut activity = FileActivity::default();
    activity.queue(request(), pending());
    activity.hold_slot(slot());
    assert!(activity.holds_slot());
    let _ = activity.take_request();
    assert!(activity.take_pending().is_some());
    assert!(!activity.is_busy() && activity.holds_slot());
    assert!(activity.take_slot().is_some());
    assert!(!activity.holds_slot());
}

#[test]
fn ending_an_operation_drops_its_request() {
    let mut activity = FileActivity::default();
    activity.queue(request(), pending());
    activity.end();
    assert!(!activity.is_busy() && !activity.is_queued());
}

#[test]
fn a_session_run_operation_has_no_request() {
    let mut activity = FileActivity::default();
    activity.begin(pending());
    assert!(activity.is_busy() && !activity.is_queued());
    assert!(activity.pending().is_some());
}
