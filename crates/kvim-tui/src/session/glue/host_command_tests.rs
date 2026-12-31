//! Tests for the host report of the session.

use super::*;
use crate::session::test_support::*;
use crate::session::{StoppedWork, WAIT_NOTICE_DELAY};

#[test]
fn the_diagnostics_command_probes_off_the_event_loop_and_opens_the_report() {
    let mut session = session(60, 12);
    // The declared minimum of the name reaches the command, so `:d` runs it.
    run_command(&mut session, "d");

    // The probe reads the executable search path, so the command opens no
    // buffer yet and the message line names the wait.
    assert_eq!(session.active_buffer().name(), "[Scratch]");
    assert_eq!(
        message(&session),
        "the host report is running; its buffer opens when it answers"
    );

    // The event loop hands the request to the bounded worker service, and one
    // command produces exactly one request.
    let request = session
        .take_host_request()
        .expect("the command asked for one probe");
    assert!(
        session.take_host_request().is_none(),
        "one command asks for one probe"
    );

    let report = request.run();
    assert_eq!(session.apply_host_report(&report), Redraw::Needed);
    assert_eq!(session.active_buffer().name(), "[Diagnostics]");
    let text = session.buffer().to_string();
    assert!(text.contains("Language servers ("), "{text}");
    assert!(text.contains("Formatters ("), "{text}");
    assert!(text.contains("rust-analyzer"), "{text}");

    // The probe answered, so the note that named the wait leaves the message
    // line with the buffer that it promised.
    assert_eq!(message(&session), "");

    // The buffer is an ordinary scratch buffer over generated text.
    assert_eq!(session.active_buffer().path(), None);
    assert!(!session.active_buffer().is_modified());
}

#[test]
fn a_second_diagnostics_command_starts_no_second_probe() {
    let mut session = session(60, 12);
    run_command(&mut session, "diagnostics");
    let request = session
        .take_host_request()
        .expect("the first command asked for one probe");

    // The probe already runs, so the second command reports the same state and
    // queues nothing.
    run_command(&mut session, "diagnostics");
    assert!(
        session.take_host_request().is_none(),
        "the running probe answers both commands"
    );

    let report = request.run();
    assert_eq!(session.apply_host_report(&report), Redraw::Needed);
    assert_eq!(
        session.buffers().len(),
        2,
        "the two commands open one buffer"
    );

    // The finished probe leaves the session ready for a fresh report.
    run_command(&mut session, "diagnostics");
    assert!(
        session.take_host_request().is_some(),
        "a later command asks for a fresh probe"
    );
}

#[test]
fn a_failed_host_probe_opens_no_buffer_and_reports_the_outcome() {
    let mut session = session(60, 12);
    run_command(&mut session, "diagnostics");
    let _request = session
        .take_host_request()
        .expect("the command asked for one probe");

    assert_eq!(
        session.abandon_host_request(HostProbeFailure::Timeout),
        Redraw::Needed
    );
    assert_eq!(message(&session), "the host report passed its deadline");
    assert_eq!(session.buffers().len(), 1, "the failure opens no buffer");

    // The abandoned probe leaves the session ready for a fresh report.
    run_command(&mut session, "diagnostics");
    assert!(session.take_host_request().is_some());
}

#[test]
fn ctrl_c_stops_a_running_host_probe_after_its_notice() {
    let mut session = session(60, 12);
    run_command(&mut session, "diagnostics");
    let request = session.take_host_request().expect("the command asked");

    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(
        message(&session),
        "the host report is running; Ctrl-C stops waiting"
    );
    press_ctrl(&mut session, 'c');

    assert_eq!(message(&session), "the host report was stopped");
    assert_eq!(session.take_stopped_work(), [StoppedWork::HostProbe]);
    // The late report changes nothing, and a new command probes again.
    assert_eq!(session.apply_host_report(&request.run()), Redraw::Skipped);
    assert_eq!(session.buffers().len(), 1);
    run_command(&mut session, "diagnostics");
    assert!(session.take_host_request().is_some());
}
