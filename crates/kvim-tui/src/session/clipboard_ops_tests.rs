//! Tests for the clipboard unit without a session.

use kvim_clipboard::ClipboardFailure;
use kvim_editor::RegisterValue;
use kvim_settings::FileSettings;
use kvim_workspace::FileBuffer;

use super::*;
use crate::clipboard::SessionClipboard;
use crate::session::test_unit::{message_of, sinks};

fn buffers() -> (Buffers, BufferId) {
    Buffers::new(FileBuffer::scratch(&FileSettings::default()))
}

fn copy_work() -> ClipboardWork {
    ClipboardWork::Copy(
        RegisterValue::characterwise("x").expect("one short line is a register value"),
    )
}

fn state() -> ClipboardState {
    ClipboardState {
        system: SessionClipboard::deferred(),
        ..ClipboardState::default()
    }
}

fn paste() -> PendingPaste {
    PendingPaste {
        command: Command::PasteAfter,
        count: None,
        register: None,
        target: None,
    }
}

#[test]
fn a_copy_waits_for_its_command_and_a_second_take_finds_none() {
    let mut unit = state();
    let mut registers = Registers::default();
    let (buffers, active) = buffers();
    let mut out = sinks();
    let mut cx = ClipboardCx {
        registers: &mut registers,
        buffers: &buffers,
        active,
        out: &mut out,
    };
    let step = unit.start(copy_work(), &mut cx);
    assert!(step.effects.is_empty());
    assert!(unit.take_request().is_some());
    assert!(unit.take_request().is_none());
    assert!(matches!(unit.activity, ClipboardActivity::Running { .. }));
}

#[test]
fn a_failed_copy_reports_a_warning_and_a_stale_result_reports_nothing() {
    let mut unit = state();
    let mut registers = Registers::default();
    let (buffers, active) = buffers();
    let mut out = sinks();
    let mut cx = ClipboardCx {
        registers: &mut registers,
        buffers: &buffers,
        active,
        out: &mut out,
    };
    let _ = unit.start(copy_work(), &mut cx);
    let _ = unit.take_request();
    let step = unit.apply_result(Err(ClipboardFailure::Failed), &mut cx);
    assert_eq!(step.redraw, Redraw::Needed);
    let stale = unit.apply_result(Err(ClipboardFailure::Failed), &mut cx);
    assert_eq!(stale.redraw, Redraw::Skipped);
    assert!(message_of(&out).is_some());
}

#[test]
fn an_abandoned_paste_without_a_target_applies_nothing() {
    let mut unit = state();
    let mut registers = Registers::default();
    let (buffers, active) = buffers();
    let mut out = sinks();
    let mut cx = ClipboardCx {
        registers: &mut registers,
        buffers: &buffers,
        active,
        out: &mut out,
    };
    let _ = unit.start(copy_work(), &mut cx);
    let ClipboardActivity::Queued { request, .. } =
        mem::replace(&mut unit.activity, ClipboardActivity::Idle)
    else {
        panic!("the deferred copy waits for its command");
    };
    unit.activity.queue(request, ClipboardWork::Paste(paste()));
    let step = unit.abandon(&mut cx);
    // A paste without a target has nothing to apply and reports nothing.
    assert!(step.effects.is_empty());
    assert!(matches!(unit.activity, ClipboardActivity::Idle));
}
