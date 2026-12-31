//! Tests for the wait for a language server. The tests build only the unit and
//! the sinks, never a session.

use kvim_core::{BufferGeneration, BufferVersion};

use super::*;
use crate::session::test_unit::{message_of, sinks};

fn revision(version: u64) -> BufferRevision {
    BufferRevision::new(
        BufferGeneration::from_number(0),
        BufferVersion::from_number(version),
    )
}

fn buffer() -> BufferId {
    BufferId::new(0)
}

/// Moves the clock of the sinks to one elapsed time.
fn at(out: &mut Sinks, elapsed: Duration) {
    out.begin(elapsed);
}

#[test]
fn a_wait_names_itself_only_after_the_notice_delay() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::from_secs(10));

    // The wait starts now, so the notice appears one delay later.
    let started = wait.refresh_notice(Some("reading a.txt".to_owned()), &mut out);
    assert_eq!(started, Redraw::Skipped);
    assert!(message_of(&out).is_none());
    assert_eq!(
        wait.deadline(),
        Some(Duration::from_secs(10) + WAIT_NOTICE_DELAY)
    );

    at(&mut out, Duration::from_secs(10) + WAIT_NOTICE_DELAY);
    let shown = wait.refresh_notice(Some("reading a.txt".to_owned()), &mut out);
    assert_eq!(shown, Redraw::Needed);
    let message = message_of(&out).expect("the notice shows");
    assert_eq!(message.text(), "reading a.txt");
    assert!(message.is_wait_notice());
    assert_eq!(wait.deadline(), None, "a noticed wait has no deadline");

    // The same text shows once, and a changed text shows again.
    assert_eq!(
        wait.refresh_notice(Some("reading a.txt".to_owned()), &mut out),
        Redraw::Skipped
    );
    assert_eq!(
        wait.refresh_notice(Some("reading b.txt".to_owned()), &mut out),
        Redraw::Needed
    );
}

#[test]
fn the_end_of_a_wait_removes_its_notice_and_nothing_else() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::ZERO);
    let _ = wait.refresh_notice(Some("opening a.txt".to_owned()), &mut out);
    at(&mut out, WAIT_NOTICE_DELAY);
    let _ = wait.refresh_notice(Some("opening a.txt".to_owned()), &mut out);
    assert!(message_of(&out).is_some_and(Message::is_wait_notice));

    assert_eq!(wait.refresh_notice(None, &mut out), Redraw::Needed);
    assert!(message_of(&out).is_none());
    assert_eq!(wait.refresh_notice(None, &mut out), Redraw::Skipped);

    // Another message stays when the wait ends.
    out.message("saved", MessageLevel::Info);
    assert_eq!(wait.refresh_notice(None, &mut out), Redraw::Skipped);
    assert_eq!(message_of(&out).map(Message::text), Some("saved"));
}

#[test]
fn an_unread_error_holds_the_notice_back() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::ZERO);
    let _ = wait.refresh_notice(Some("opening a.txt".to_owned()), &mut out);
    out.message("cannot save b.txt", MessageLevel::Error);
    if let Some(message) = &mut out.messages.message {
        message.unread = true;
    }
    at(&mut out, WAIT_NOTICE_DELAY);

    let held = wait.refresh_notice(Some("opening a.txt".to_owned()), &mut out);

    assert_eq!(held, Redraw::Skipped);
    assert_eq!(
        message_of(&out).map(Message::text),
        Some("cannot save b.txt")
    );
}

#[test]
fn ending_the_wait_counts_the_next_wait_from_zero_and_reports_a_removed_notice() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::ZERO);
    let _ = wait.refresh_notice(Some("waiting for a server".to_owned()), &mut out);
    at(&mut out, WAIT_NOTICE_DELAY);
    let _ = wait.refresh_notice(Some("waiting for a server".to_owned()), &mut out);

    assert!(wait.end_wait(&mut out), "the notice was on the line");
    assert!(message_of(&out).is_none());
    assert!(!wait.end_wait(&mut out), "no notice remains");

    let restarted = wait.refresh_notice(Some("waiting for a server".to_owned()), &mut out);
    assert_eq!(
        restarted,
        Redraw::Skipped,
        "the new wait counts its own time"
    );
}

#[test]
fn older_findings_appear_after_the_delay_and_stay_until_the_text_is_current() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::from_secs(5));

    assert_eq!(
        wait.refresh_older(buffer(), Some(revision(1)), &mut out),
        Redraw::Skipped
    );
    assert!(
        wait.older_findings()
            .is_some_and(|older| !older.names(buffer()))
    );
    assert_eq!(
        wait.older_deadline(),
        Some(Duration::from_secs(5) + WAIT_NOTICE_DELAY)
    );

    at(&mut out, Duration::from_secs(5) + WAIT_NOTICE_DELAY);
    assert_eq!(
        wait.refresh_older(buffer(), Some(revision(1)), &mut out),
        Redraw::Needed
    );
    assert!(
        wait.older_findings()
            .is_some_and(|older| older.names(buffer()))
    );
    assert_eq!(wait.older_deadline(), None);

    // A shown state stays across a newer text, so typing never flickers it.
    assert_eq!(
        wait.refresh_older(buffer(), Some(revision(2)), &mut out),
        Redraw::Skipped
    );
    assert!(
        wait.older_findings()
            .is_some_and(|older| older.names(buffer()))
    );

    // Current findings end the state.
    assert_eq!(wait.refresh_older(buffer(), None, &mut out), Redraw::Needed);
    assert!(wait.older_findings().is_none());
    assert_eq!(
        wait.refresh_older(buffer(), None, &mut out),
        Redraw::Skipped
    );
}

#[test]
fn a_newer_text_restarts_the_count_of_an_unshown_state() {
    let mut out = sinks();
    let mut wait = LanguageWait::default();
    at(&mut out, Duration::ZERO);
    let _ = wait.refresh_older(buffer(), Some(revision(1)), &mut out);

    at(&mut out, WAIT_NOTICE_DELAY / 2);
    let _ = wait.refresh_older(buffer(), Some(revision(2)), &mut out);

    assert_eq!(
        wait.older_deadline(),
        Some(WAIT_NOTICE_DELAY / 2 + WAIT_NOTICE_DELAY),
        "the newer text starts a new count"
    );
}

#[test]
fn a_float_closes_once() {
    let mut wait = LanguageWait::default();
    assert!(wait.float().is_none());
    assert_eq!(wait.close_float(), Redraw::Skipped);

    wait.show_float(Float::hover("Hover", &[]));
    assert!(wait.float().is_some());
    assert_eq!(wait.close_float(), Redraw::Needed);
    assert!(wait.float().is_none());
    assert_eq!(wait.close_float(), Redraw::Skipped);
}
