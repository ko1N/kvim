use kvim_input::Operator;

use super::*;
use crate::session::file_ops::save::NO_FILE_NAME_NOTE;
use crate::session::test_support::*;

#[test]
fn a_view_only_editor_refuses_a_command_that_writes_before_any_owner_sees_it() {
    let mut session = session(60, 20).with_access(EditorAccess::ViewOnly);

    let redraw = session.dispatch_command(Command::SaveBuffer, None, None, None);

    assert_eq!(redraw, Redraw::Needed);
    assert_eq!(
        session.out.take_outcome(),
        ReductionOutcome::Refused(Refusal::ViewOnly)
    );
    assert!(session.take_file_request().is_none(), "nothing was saved");
}

#[test]
fn a_pending_operator_takes_the_command_before_its_family() {
    let mut session = with_text(&["one", "two"]);
    let operator = PendingOperator {
        operator: Operator::Delete,
        count: None,
    };

    let _ = session.dispatch_command(Command::MoveLastLine, None, None, Some(operator));

    assert_ne!(
        session.buffer().to_string(),
        "one\ntwo\n",
        "the operator acted on the motion of the recorded-motion family"
    );
}

#[test]
fn an_open_prompt_line_takes_its_commands_before_the_picker_and_the_family() {
    let mut session = session(60, 20);
    press(&mut session, '/');
    type_keys(&mut session, "ab");

    let _ = session.dispatch_command(Command::PromptDeleteBackward, None, None, None);

    assert_eq!(prompt_text(&session), "a");
}

#[test]
fn an_open_picker_takes_the_commands_that_no_prompt_line_owns() {
    let mut session = session(60, 20);
    let _ = session.dispatch_command(Command::OpenBufferPicker, None, None, None);
    assert!(session.picker.open.is_some());

    let _ = session.dispatch_command(Command::SaveBuffer, None, None, None);

    assert!(session.take_file_request().is_none(), "the save never ran");
    assert_ne!(message(&session), NO_FILE_NAME_NOTE);
}

#[test]
fn the_focused_sidebar_takes_its_motions_and_passes_the_rest_to_the_family() {
    let mut session = sidebar_session(&["a.rs", "b.rs"]);
    press_ctrl(&mut session, 'e');
    assert!(session.sidebar_has_focus());
    let before = session.sidebar.tree.selected_entry_name();

    let redraw = session.dispatch_command(Command::MoveDown, None, None, None);

    assert_eq!(redraw, Redraw::Needed);
    assert_ne!(
        session.sidebar.tree.selected_entry_name(),
        before,
        "the sidebar moved its selection"
    );
    let _ = session.dispatch_command(Command::SaveBuffer, None, None, None);
    assert_eq!(message(&session), NO_FILE_NAME_NOTE);
}

#[test]
fn a_family_command_runs_its_owner() {
    let mut session = session(60, 20);

    let redraw = session.dispatch_command(Command::OpenFilePicker, None, None, None);

    assert_eq!(redraw, Redraw::Needed);
    assert!(session.picker.open.is_some());
}

#[test]
fn a_command_without_a_family_reaches_the_window_tree_and_then_the_editing_state() {
    let mut session = session(80, 24);
    let windows = session.windows.window_ids().len();

    let _ = session.dispatch_command(Command::SplitAdaptive, None, None, None);
    assert_eq!(
        session.windows.window_ids().len(),
        windows + 1,
        "the window tree took the split"
    );

    let mut text = with_text(&["one", "two"]);
    let _ = text.dispatch_command(Command::MoveDown, None, None, None);
    assert_eq!(text.buffer().to_string(), "one\ntwo\n");
}
