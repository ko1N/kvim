//! Tests for the host command line unit, built without a session.

use std::sync::Arc;

use ratatui::layout::Rect;

use kvim_path::WorktreeRoot;
use kvim_ui::{WindowLimits, WindowTree};
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::test_unit::{message_of, sinks};

fn window() -> WindowId {
    WindowTree::new("editor", Rect::new(0, 0, 80, 24), WindowLimits::default()).focused_window()
}

fn root(directory: &TempDir) -> Arc<WorktreeRoot> {
    Arc::new(WorktreeRoot::open(&directory.path).expect("the test workspace root exists"))
}

#[test]
fn a_session_identity_is_never_reused() {
    let mut line = HostCommandLine::new();
    let first = line.session.open();
    assert!(line.session.is_current(first));
    assert!(line.session.close(first));
    assert!(!line.session.is_current(first));
    assert!(!line.session.close(first), "a closed session closes once");
    let second = line.session.open();
    assert_ne!(first, second);
    assert!(!line.session.is_current(first));
}

#[test]
fn a_completion_queues_only_for_the_open_session_with_a_path_argument() {
    let directory = TempDir::new("host-command-completion");
    let mut line = HostCommandLine::new();
    assert!(
        line.queue_completion(1, 1, "e src", root(&directory))
            .is_none(),
        "no session is open"
    );
    let session = line.session.open();
    assert!(
        line.queue_completion(session, 0, "e src", root(&directory))
            .is_none()
    );
    assert!(
        line.queue_completion(session, 1, "w", root(&directory))
            .is_none()
    );
    assert!(matches!(
        line.queue_completion(session, 1, "e src", root(&directory)),
        Some(CompletionWalk::HostQueued { request: 1, .. })
    ));
}

#[test]
fn a_walk_that_is_no_finished_host_completion_stays_as_it_was() {
    let mut walk = CompletionWalk::Unasked;
    assert!(HostCommandLine::take_completion(&mut walk).is_none());
    assert!(matches!(walk, CompletionWalk::Unasked));
}

#[test]
fn a_second_report_command_queues_no_second_probe() {
    let mut line = HostCommandLine::new();
    let mut out = sinks();
    let languages = LanguageRegistry::first_release();
    let window = window();
    line.ask_report(languages, PathBuf::new(), window, &mut out);
    assert_eq!(
        message_of(&out).map(|message| message.text()),
        Some(HOST_REPORT_RUNNING)
    );
    assert!(line.probe_waits());
    line.ask_report(languages, PathBuf::new(), window, &mut out);
    assert!(line.probe.take_request().is_some());
    assert!(line.probe.take_request().is_none());
    assert!(line.probe_waits(), "the taken probe still runs");
    assert_eq!(line.finish_report(), Some(window));
    assert_eq!(line.finish_report(), None);
    assert!(!line.probe_waits());
}

#[test]
fn stopping_reports_whether_the_event_loop_took_the_request() {
    let mut line = HostCommandLine::new();
    let mut out = sinks();
    let window = window();
    line.ask_report(
        LanguageRegistry::first_release(),
        PathBuf::new(),
        window,
        &mut out,
    );
    assert!(!line.stop_probe(&mut out), "the request still waits");
    line.ask_report(
        LanguageRegistry::first_release(),
        PathBuf::new(),
        window,
        &mut out,
    );
    let _ = line.probe.take_request();
    assert!(line.stop_probe(&mut out), "the job must be cancelled");
    assert!(!line.probe_waits());
}
