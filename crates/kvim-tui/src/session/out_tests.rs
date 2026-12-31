use std::time::Duration;

use kvim_editor::CommandOutcome;

use super::*;
use crate::session::test_unit::{env, message_of, sinks};

#[test]
fn a_message_reaches_the_line_and_the_log() {
    let mut out = sinks();
    out.message("hello", MessageLevel::Info);
    assert_eq!(message_of(&out).map(Message::text), Some("hello"));
    assert!(out.messages.log.snapshot().contains("hello"));
}

#[test]
fn a_refusal_sets_the_outcome_and_the_warning() {
    let mut out = sinks();
    let redraw = out.refuse(Refusal::ViewOnly);
    assert_eq!(redraw, Redraw::Needed);
    assert_eq!(
        out.take_outcome(),
        ReductionOutcome::Refused(Refusal::ViewOnly)
    );
    assert_eq!(out.take_outcome(), ReductionOutcome::Applied);
    assert_eq!(
        message_of(&out).map(Message::level),
        Some(MessageLevel::Warning)
    );
}

#[test]
fn a_command_outcome_reports_its_own_line() {
    let mut out = sinks();
    assert_eq!(out.report(CommandOutcome::SearchMissed), Redraw::Needed);
    assert_eq!(message_of(&out).map(Message::text), Some("no match"));
    assert_eq!(out.report(CommandOutcome::Unhandled), Redraw::Skipped);
    assert_eq!(out.clear_message(), Redraw::Needed);
    assert_eq!(out.clear_message(), Redraw::Skipped);
}

#[test]
fn the_clock_never_runs_backward() {
    let mut out = sinks();
    out.begin(Duration::from_secs(5));
    out.begin(Duration::from_secs(2));
    assert_eq!(out.clock, Duration::from_secs(5));
}

#[test]
fn the_environment_shortens_the_home_directory() {
    let directory = kvim_workspace::temp::TempDir::new("out-env");
    let mut facts = env(&directory.path);
    facts.home_directory = Some(directory.path.clone());
    assert_eq!(facts.shown_path(&directory.path), "~");
    assert_eq!(facts.shown_path(&directory.path.join("a.rs")), "~/a.rs");
}
