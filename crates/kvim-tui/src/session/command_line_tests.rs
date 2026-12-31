//! Tests for the command line of the session.

use kvim_input::{CommandLineCommand, Mode};
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;

use crate::completion::CompletionOutcome;
use crate::session::types::RunState;

use super::*;
use crate::session::test_support::*;

#[test]
fn the_command_line_runs_the_fixed_command_set_and_rejects_the_rest() {
    let mut session = session(60, 12);
    press(&mut session, 'i');
    type_keys(&mut session, "one");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "two");
    press_code(&mut session, KeyCode::Esc);

    // `:<number>` moves the cursor to that line.
    press(&mut session, ':');
    type_keys(&mut session, "1");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.mode(), Mode::Normal);
    assert_eq!(message(&session), "");

    // Every unknown line is a typed rejection.
    press(&mut session, ':');
    type_keys(&mut session, "wqall");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );

    // A scratch buffer holds no file name, so `:w` needs one first.
    press(&mut session, ':');
    type_keys(&mut session, "w");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        message(&session),
        "the buffer holds no file name; use :w <path> to name one"
    );

    // A buffer without a file name refuses the reload and asks nothing,
    // because no file can replace its text.
    press(&mut session, ':');
    type_keys(&mut session, "e");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        message(&session),
        "the buffer holds no file name; use :w <path> to name one"
    );
    assert_eq!(question(&session), "", "a refusal asks nothing");

    // `:q` refuses to lose the unsaved changes.
    run_command(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(message(&session), SCRATCH_REFUSAL);

    // `:q!` discards them and ends the editor.
    press(&mut session, ':');
    type_keys(&mut session, "q!");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn the_command_line_completes_a_command_name_and_wraps_the_cycle() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "q");
    assert!(!completing(&session), "the typed text opens no completion");

    // The completion offers the full names. The text holds no `!`, so the
    // offer holds `qa` and `quit`.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "qa");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // An empty line names every command, so the first cycle writes the first
    // candidate and opens the list.
    press(&mut session, ':');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "diagnostics");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    for expected in [
        "edit", "logs", "qa", "quit", "recover", "wa", "wq", "wqa", "write", "x", "xa",
    ] {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), expected);
    }

    // The candidates stay anchored to the typed text, so the cycle wraps
    // instead of narrowing the list to the written candidate.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "diagnostics");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
}

#[test]
fn no_completion_cycle_writes_a_force_variant_that_the_user_did_not_type() {
    let mut session = modified_session();
    press(&mut session, ':');
    type_keys(&mut session, "qu");

    // `quit!` discards the unsaved changes and asks nothing, so no cycle of a
    // text without a `!` writes it.
    for _ in 0..4 {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), "quit");
    }

    // The completed line runs `:quit`, which refuses to discard.
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(message(&session), SCRATCH_REFUSAL);
}

#[test]
fn the_command_line_completion_answers_the_size_of_its_candidate_set() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "w");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "wa");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    for expected in ["wq", "wqa", "write"] {
        press_code(&mut session, KeyCode::Tab);
        assert_eq!(prompt_text(&session), expected);
    }
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        prompt_text(&session),
        "wa",
        "the list holds the four names that start with `w` alone"
    );
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // One candidate completes the line and opens no list.
    press(&mut session, ':');
    type_keys(&mut session, "wqa");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "wqa");
    assert_eq!(
        completion_outcome(&session),
        CompletionOutcome::Completed,
        "one candidate needs no list"
    );
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // A text that names no command changes nothing and reports nothing.
    press(&mut session, ':');
    type_keys(&mut session, "z");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "z");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");

    // A line number is no name, so the digits offer no candidate.
    press_code(&mut session, KeyCode::Backspace);
    type_keys(&mut session, "42");
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "42");
    assert!(!completing(&session));
}

#[test]
fn the_command_line_completion_cycles_backward_and_restores_the_typed_text() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "w");

    // A backward cycle from the typed text wraps to the last candidate.
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "write");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "wqa");
    press_code(&mut session, KeyCode::BackTab);
    assert_eq!(prompt_text(&session), "wq");

    // The first cancel restores the typed text and closes the list.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "w");
    assert!(!completing(&session));
    assert!(
        session.visible().prompt.is_some(),
        "the first cancel keeps the command line open"
    );

    // The second cancel closes the command line.
    press_code(&mut session, KeyCode::Esc);
    assert!(session.visible().prompt.is_none());
    assert_eq!(session.mode(), Mode::Normal);
}

#[test]
fn one_typed_key_after_a_cycle_closes_the_list_and_reads_the_new_line() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    // An empty line names every command, so the second cycle reaches `edit`
    // and the list stays open.
    press_code(&mut session, KeyCode::Tab);
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);

    // The typed key continues from the line as it is shown.
    press(&mut session, '!');
    assert_eq!(prompt_text(&session), "edit!");
    assert!(
        !completing(&session),
        "one insert closes the candidate list"
    );

    // The next completion reads the new line and offers `edit!` alone, so it
    // never reuses the candidates of the closed list.
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit!");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Completed);

    // One delete closes the list too, and the completion answers `edit` again.
    press_code(&mut session, KeyCode::Backspace);
    assert!(!completing(&session));
    assert_eq!(prompt_text(&session), "edit");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(
        prompt_text(&session),
        "edit",
        "the new line holds no `!`, so it offers `edit` alone"
    );
    assert_eq!(completion_outcome(&session), CompletionOutcome::Completed);
}

#[test]
fn enter_runs_the_command_that_the_completion_wrote_into_the_line() {
    let mut session = modified_session();
    press(&mut session, ':');
    type_keys(&mut session, "qu!");
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "quit!");

    // The line shows `quit!`, so `Enter` discards the changes and asks nothing.
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(question(&session), "");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn the_line_number_command_records_one_jump() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    press(&mut session, ':');
    type_keys(&mut session, "4");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(session.cursor().line().get(), 3);

    press_ctrl(&mut session, 'o');
    assert_eq!(
        session.cursor().line().get(),
        0,
        "`Ctrl-O` returns to the line under the command line"
    );
}

#[test]
fn a_typed_path_expands_before_the_write() {
    // The command and the file that then holds the buffer text.
    for (command, file) in [
        ("w $OUT/c.txt", "dir/c.txt"),
        ("w ${OUT}/c.txt", "dir/c.txt"),
        ("w %.bak", "a.txt.bak"),
        ("w %:h/d.txt", "d.txt"),
        ("w ~/h.txt", "dir/h.txt"),
        (r"w \$OUT", "$OUT"),
        ("w $UNSET", "$UNSET"),
        ("wq! $OUT/c.txt", "dir/c.txt"),
    ] {
        let (directory, session) = write_to_session("expand-write");
        let home = directory.path.join("dir");
        let mut session = session
            .with_variables(test_variables)
            .with_home_directory(home);

        run_command(&mut session, command);
        run_file_request(&mut session);

        assert_eq!(read(&directory, file), "xalpha\n", "{command}");
    }
}

#[test]
fn a_typed_path_expands_before_the_open() {
    let (directory, session) = write_to_session("expand-open");
    let mut session = session.with_variables(test_variables);

    run_command(&mut session, "e $B");
    run_file_request(&mut session);

    let path = directory.path.join("b.txt");
    assert_eq!(session.active_buffer().path(), Some(path.as_path()));
}

#[test]
fn a_path_that_cannot_expand_names_the_reason() {
    for (command, note) in [
        (
            "w %",
            "cannot save: the buffer holds no file name for % (%)",
        ),
        (
            "e %:t",
            "cannot open: the buffer holds no file name for % (%:t)",
        ),
    ] {
        let directory = TempDir::new("expand-refused");
        let mut session = file_session(&directory.path);

        run_command(&mut session, command);

        assert_eq!(message(&session), note);
        assert!(session.take_file_request().is_none(), "{command}");
    }
}

#[test]
fn an_unsupported_modifier_names_itself() {
    let (_directory, mut session) = hold_session("expand-modifier");

    run_command(&mut session, "e %:t");

    assert_eq!(
        message(&session),
        "cannot open: % supports no modifier but :h (%:t)"
    );
    assert!(session.take_file_request().is_none());
}

#[test]
fn a_path_of_a_host_call_names_itself() {
    let (directory, session) = write_to_session("expand-host");
    let mut session = session.with_variables(test_variables);

    let _ = session.run_command_line_command(CommandLineCommand::WriteTo("$OUT".into()));
    run_file_request(&mut session);

    assert_eq!(read(&directory, "$OUT"), "xalpha\n");
}
