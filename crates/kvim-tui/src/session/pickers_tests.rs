use kvim_input::Command;
use kvim_workspace::PickerKind;

use super::*;
use crate::session::test_unit::{env, sinks};

fn open_slot(directory: &std::path::Path) -> (PickerSlot, Env) {
    let facts = env(directory);
    let mut slot = PickerSlot::default();
    slot.open(PickerKind::Buffers, Vec::new(), &facts);
    (slot, facts)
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
            candidates: Vec::new().into(),
            coverage: kvim_ui::CandidateCoverage::Complete,
            oversized_ignore_files: Vec::new(),
        },
        &facts,
    );

    assert_eq!(redraw, Redraw::Skipped);
    assert!(slot.take_request().is_none());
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
