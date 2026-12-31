//! Tests for the queue of held input. The tests build only the queue and the
//! sinks, never a session.

use kvim_terminal::{Key, KeyCode, PasteText};

use super::*;
use crate::session::test_unit::{message_of, sinks};

fn key(character: char) -> HeldInput {
    HeldInput::Event(TerminalEvent::Key(Key::plain(KeyCode::Char(character))))
}

fn paste(text: &str) -> HeldInput {
    HeldInput::Paste(PasteText::new(text).expect("the text is a valid paste"))
}

/// The limit that no test of this file reaches.
const FILE_BYTES: u64 = 4 * 1024 * 1024;

#[test]
fn input_replays_in_arrival_order() {
    let mut out = sinks();
    let mut hold = InputHold::default();
    for character in ['a', 'b', 'c'] {
        assert_eq!(
            hold.push(
                key(character),
                Some(InputWait::FileLoad),
                FILE_BYTES,
                &mut out
            ),
            Redraw::Skipped
        );
    }

    let first = hold.begin_replay().expect("three inputs wait");
    assert!(matches!(
        first.input,
        HeldInput::Event(TerminalEvent::Key(key)) if key.code() == KeyCode::Char('a')
    ));
    assert_eq!(first.rest.len(), 2);
    // The queue left the hold, so an input that arrives meanwhile meets an
    // empty hold.
    assert!(hold.is_empty());
    hold.start_replay();
    assert!(hold.replaying());
    hold.finish_replay(first.rest);
    assert!(!hold.replaying());
    assert!(!hold.is_empty());

    let second = hold.begin_replay().expect("two inputs wait");
    assert!(matches!(
        second.input,
        HeldInput::Event(TerminalEvent::Key(key)) if key.code() == KeyCode::Char('b')
    ));
}

#[test]
fn an_empty_hold_replays_nothing_and_forgets_its_full_report() {
    let mut out = sinks();
    let mut hold = InputHold::default();
    assert!(hold.begin_replay().is_none());

    // One byte of room: the second paste fills the queue, and the report comes
    // once.
    assert_eq!(
        hold.push(paste("a"), Some(InputWait::ClipboardPaste), 1, &mut out),
        Redraw::Skipped
    );
    assert_eq!(
        hold.push(paste("b"), Some(InputWait::ClipboardPaste), 1, &mut out),
        Redraw::Needed
    );
    let replay = hold.begin_replay().expect("one input waits");
    assert!(hold.begin_replay().is_none());
    hold.finish_replay(replay.rest);
    // The report latch is clear again after the empty queue, so the next full
    // queue reports anew.
    assert_eq!(
        hold.push(paste("a"), Some(InputWait::ClipboardPaste), 1, &mut out),
        Redraw::Skipped
    );
    assert_eq!(
        hold.push(paste("b"), Some(InputWait::ClipboardPaste), 1, &mut out),
        Redraw::Needed
    );
}

#[test]
fn a_full_queue_ignores_input_and_reports_once_per_operation() {
    let mut out = sinks();
    let mut hold = InputHold::default();
    for _ in 0..HELD_INPUTS_MAX {
        assert_eq!(
            hold.push(
                key('x'),
                Some(InputWait::ClipboardPaste),
                FILE_BYTES,
                &mut out
            ),
            Redraw::Skipped
        );
    }

    assert_eq!(
        hold.push(
            key('y'),
            Some(InputWait::ClipboardPaste),
            FILE_BYTES,
            &mut out
        ),
        Redraw::Needed
    );
    assert_eq!(
        message_of(&out).map(|message| message.text()),
        Some(HELD_INPUT_FULL_NOTE)
    );
    // The note appears once, and the ignored input is gone.
    assert_eq!(
        hold.push(
            key('z'),
            Some(InputWait::ClipboardPaste),
            FILE_BYTES,
            &mut out
        ),
        Redraw::Skipped
    );
}

#[test]
fn the_full_note_names_the_operation_that_input_waits_for() {
    for (wait, note) in [
        (Some(InputWait::FileLoad), HELD_FILE_FULL_NOTE),
        (Some(InputWait::ClosingSave), HELD_FILE_FULL_NOTE),
        (Some(InputWait::TreeChange), HELD_FILE_FULL_NOTE),
        (Some(InputWait::ClipboardPaste), HELD_INPUT_FULL_NOTE),
        (None, HELD_INPUT_FULL_NOTE),
    ] {
        let mut out = sinks();
        let mut hold = InputHold::default();
        // No byte of room, so the first paste is the one that the queue refuses.
        assert_eq!(hold.push(paste("a"), wait, 0, &mut out), Redraw::Needed);
        assert_eq!(message_of(&out).map(|message| message.text()), Some(note));
    }
}

#[test]
fn the_held_pastes_never_pass_the_byte_limit_of_one_file() {
    let mut out = sinks();
    let mut hold = InputHold::default();
    assert_eq!(
        hold.push(paste("abcd"), Some(InputWait::FileLoad), 6, &mut out),
        Redraw::Skipped
    );
    // The sum of the bytes would be eight, which no buffer holds.
    assert_eq!(
        hold.push(paste("efgh"), Some(InputWait::FileLoad), 6, &mut out),
        Redraw::Needed
    );
    // A replayed paste gives its bytes back.
    let replay = hold.begin_replay().expect("one paste waits");
    hold.finish_replay(replay.rest);
    assert_eq!(
        hold.push(paste("efgh"), Some(InputWait::FileLoad), 6, &mut out),
        Redraw::Skipped
    );
}

#[test]
fn dropping_every_input_clears_the_queue_the_bytes_and_the_report() {
    let mut out = sinks();
    let mut hold = InputHold::default();
    assert_eq!(
        hold.push(paste("abcd"), Some(InputWait::FileLoad), 4, &mut out),
        Redraw::Skipped
    );
    assert_eq!(
        hold.push(paste("e"), Some(InputWait::FileLoad), 4, &mut out),
        Redraw::Needed
    );

    hold.drop_all();

    assert!(hold.is_empty());
    assert_eq!(
        hold.push(paste("abcd"), Some(InputWait::FileLoad), 4, &mut out),
        Redraw::Skipped,
        "the bytes are free again"
    );
    assert_eq!(
        hold.push(paste("e"), Some(InputWait::FileLoad), 4, &mut out),
        Redraw::Needed,
        "the report latch is clear again"
    );
}
