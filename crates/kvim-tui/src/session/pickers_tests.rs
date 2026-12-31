use kvim_input::Command;
use kvim_workspace::PickerKind;

use super::*;
use crate::session::test_unit::{env, message_of, sinks};

fn open_slot(directory: &std::path::Path) -> (PickerSlot, Env) {
    let facts = env(directory);
    let mut slot = PickerSlot::default();
    slot.open(PickerKind::Buffers, Vec::new(), &facts);
    (slot, facts)
}

#[test]
fn opening_a_picker_fills_the_slot() {
    let directory = kvim_workspace::temp::TempDir::new("pickers-open");
    let (slot, _facts) = open_slot(&directory.path);

    assert!(slot.open.is_some());
}

#[test]
fn a_selection_command_redraws_and_another_command_does_not() {
    let directory = kvim_workspace::temp::TempDir::new("pickers-command");
    let (mut slot, facts) = open_slot(&directory.path);

    assert_eq!(
        slot.command(Command::PickerSelectNext, &facts),
        Redraw::Needed
    );
    assert_eq!(slot.command(Command::MoveLeft, &facts), Redraw::Skipped);
}

#[test]
fn a_result_for_a_closed_picker_changes_nothing() {
    let directory = kvim_workspace::temp::TempDir::new("pickers-closed");
    let facts = env(&directory.path);
    let mut slot = PickerSlot::default();

    let redraw = slot.apply_result(
        PickerResult::Candidates {
            query: String::new(),
            candidates: Vec::new(),
            coverage: kvim_ui::CandidateCoverage::Complete,
            oversized_ignore_files: Vec::new(),
        },
        &facts,
    );

    assert_eq!(redraw, Redraw::Skipped);
    assert!(slot.take_request().is_none());
}

#[test]
fn a_missing_ripgrep_is_named_once() {
    let directory = kvim_workspace::temp::TempDir::new("pickers-missing");
    let (mut slot, _facts) = open_slot(&directory.path);
    let mut out = sinks();

    let first = slot.abandon(
        RequestSlot::Candidates,
        PickerFailure::CommandMissing,
        &mut out,
    );

    assert_eq!(first, Redraw::Needed);
    assert_eq!(
        message_of(&out).map(|message| message.text()),
        Some(RIPGREP_MISSING_NOTE)
    );
    assert_eq!(out.clear_message(), Redraw::Needed);

    let _ = slot.abandon(
        RequestSlot::Candidates,
        PickerFailure::CommandMissing,
        &mut out,
    );

    assert!(
        message_of(&out).is_none(),
        "the second failure says nothing"
    );
}

#[test]
fn an_abandoned_request_of_a_closed_picker_changes_nothing() {
    let mut slot = PickerSlot::default();
    let mut out = sinks();

    let redraw = slot.abandon(
        RequestSlot::Preview,
        PickerFailure::CommandMissing,
        &mut out,
    );

    assert_eq!(redraw, Redraw::Skipped);
    assert!(!slot.ripgrep_reported);
}
