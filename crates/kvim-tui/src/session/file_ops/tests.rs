//! Tests for the waiting operations of the file state. They build only
//! [`FileOps`] and never a session.

use kvim_workspace::BufferId;

use super::*;

/// One write of an own file that waits.
fn own_write(buffer: u32) -> WaitingWrite {
    WaitingWrite::Buffer {
        buffer: BufferId::new(buffer),
        step: SaveStep::Write(FormatBeforeSave::Silent, SaveGoal::Own(SaveIntent::Checked)),
        run: None,
    }
}

/// One reload that input waits for.
fn reload(buffer: u32) -> BlockingFile {
    BlockingFile::Reload {
        buffer: BufferId::new(buffer),
        unsaved: UnsavedChanges::Protect,
    }
}

#[test]
fn a_write_of_every_buffer_replaces_the_waiting_writes_of_own_files() {
    let mut files = FileOps::default();
    files.wait_write(own_write(1));
    files.wait_write(own_write(2));
    assert!(files.write_waits());

    files.wait_write(WaitingWrite::All {
        intent: SaveIntent::Checked,
        end: RunEnd::Stay,
    });

    assert_eq!(files.waiting.writes.len(), 1);
    assert!(matches!(
        files.waiting.writes.front(),
        Some(WaitingWrite::All { .. })
    ));
}

#[test]
fn one_blocking_operation_waits_and_a_second_is_refused() {
    let mut files = FileOps::default();
    assert!(files.wait_blocking(reload(1)));
    assert!(
        !files.wait_blocking(reload(2)),
        "input waits for one operation"
    );
    assert!(matches!(
        files.waiting.blocking,
        Some(BlockingFile::Reload { buffer, .. }) if buffer == BufferId::new(1)
    ));
}

#[test]
fn the_writes_start_before_the_operation_that_input_waits_for() {
    let mut files = FileOps::default();
    assert!(files.wait_blocking(reload(1)));
    files.wait_write(own_write(2));

    assert!(matches!(
        files.next_waiting(false, false),
        NextWaiting::Write(WaitingWrite::Buffer { buffer, .. }) if buffer == BufferId::new(2)
    ));
    assert!(matches!(
        files.next_waiting(false, false),
        NextWaiting::Blocking(BlockingFile::Reload { .. })
    ));
    assert!(matches!(
        files.next_waiting(false, false),
        NextWaiting::Nothing
    ));
}

#[test]
fn nothing_starts_while_a_question_waits_for_its_answer() {
    let mut files = FileOps::default();
    files.wait_write(own_write(1));

    assert!(matches!(
        files.next_waiting(true, false),
        NextWaiting::Nothing
    ));
    assert!(
        files.write_waits(),
        "a refused start leaves the write in its queue"
    );
    assert!(matches!(
        files.next_waiting(false, false),
        NextWaiting::Write(_)
    ));
}

#[test]
fn a_write_after_a_format_waits_while_the_format_runs() {
    let mut files = FileOps::default();
    files.wait_write(WaitingWrite::Buffer {
        buffer: BufferId::new(1),
        step: SaveStep::Format(SaveIntent::Checked),
        run: None,
    });

    assert!(matches!(
        files.next_waiting(false, true),
        NextWaiting::Nothing
    ));
    assert!(matches!(
        files.next_waiting(false, false),
        NextWaiting::Write(_)
    ));
}

#[test]
fn the_waiting_writes_say_whether_the_editor_quits_after_them() {
    let mut files = FileOps::default();
    files.wait_write(own_write(1));
    assert!(!files.waiting.write_quits());

    files.wait_write(WaitingWrite::All {
        intent: SaveIntent::Checked,
        end: RunEnd::Quit,
    });
    assert!(files.waiting.write_quits());
}
