//! Tests for the clipboard work of the session.

use kvim_clipboard::ClipboardFailure;
use kvim_core::COPIED_TEXT_BYTES_MAX;
use kvim_path::WorktreeRelativePath;
use kvim_runtime::ProcessOutput;
use kvim_terminal::{KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;

use crate::clipboard::SessionClipboard;
use crate::session::held_input::{HELD_INPUT_FULL_NOTE, HELD_INPUTS_MAX};

use super::*;
use crate::session::test_support::*;

#[test]
fn a_yank_sends_the_register_value_to_the_system_clipboard() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert_eq!(
        clipboard_text(&mut session),
        "alpha\n",
        "a linewise yank carries its line ending across the boundary"
    );
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output(""))),
        Redraw::Skipped,
        "a clipboard write that succeeded reports nothing"
    );
    assert_eq!(message(&session), "");
}

#[test]
fn a_failed_clipboard_write_keeps_the_register_value() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Failed));
    assert!(
        message(&session).contains("register still holds the value"),
        "the yank succeeded, so the report names the clipboard alone: {}",
        message(&session)
    );

    // The register survived the failure, so a paste still returns the value.
    type_keys(&mut session, "p");
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn a_paste_takes_the_register_while_the_own_value_is_not_in_the_clipboard() {
    /// How far the write of the yank came when `p` follows it.
    #[derive(Clone, Copy, Debug)]
    enum Write {
        Queued,
        Running,
        Failed(ClipboardFailure),
    }

    for write in [
        Write::Queued,
        Write::Running,
        Write::Failed(ClipboardFailure::Timeout),
        Write::Failed(ClipboardFailure::Cancelled),
        Write::Failed(ClipboardFailure::Failed),
        Write::Failed(ClipboardFailure::Refused),
    ] {
        let mut session = clipboard_session(&["abcd", "efgh"]);
        press_ctrl(&mut session, 'v');
        type_keys(&mut session, "jly");
        match write {
            Write::Queued => {}
            Write::Running => {
                let _ = clipboard_text(&mut session);
            }
            Write::Failed(failure) => {
                let _ = clipboard_text(&mut session);
                let _ = session.apply_clipboard_result(Err(failure));
            }
        }

        // The clipboard still holds an older text, so the paste reads none of it
        // and keeps the block shape of the register.
        type_keys(&mut session, "p");
        assert_eq!(
            session.buffer().to_string(),
            "aabbcd\neeffgh\n",
            "{write:?}"
        );
        let waiting = session
            .take_clipboard_request()
            .map(|request| request.stdin);
        match write {
            // The write that did not start yet still happens.
            Write::Queued => assert_eq!(waiting, Some(b"ab\nef".to_vec())),
            Write::Running | Write::Failed(_) => assert_eq!(waiting, None, "{write:?}"),
        }
    }
}

#[test]
fn a_write_that_reported_no_outcome_reports_nothing() {
    for failure in [ClipboardFailure::Timeout, ClipboardFailure::Cancelled] {
        let mut session = clipboard_session(&["alpha", "beta"]);
        type_keys(&mut session, "yy");
        assert_eq!(clipboard_text(&mut session), "alpha\n");
        assert_eq!(
            session.apply_clipboard_result(Err(failure)),
            Redraw::Skipped,
            "{failure} proves no clipboard failure, so nothing changes"
        );
        assert_eq!(message(&session), "", "{failure} reports nothing");
    }
}

#[test]
fn a_cut_of_more_than_one_mebibyte_reaches_the_clipboard_and_pastes_back() {
    let long = format!("{}\n", "x".repeat(600 * 1024));
    let mut session = clipboard_session(&["alpha"]);
    for _ in 0..2 {
        type_keys(&mut session, "p");
        answer_paste(&mut session, &long);
    }

    type_keys(&mut session, "ggdG");
    let written = clipboard_text(&mut session);
    assert!(written.len() > 1024 * 1024);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));
    type_keys(&mut session, "p");
    answer_paste(&mut session, &written);

    assert_eq!(session.buffer().to_string(), format!("\n{written}"));
}

#[test]
fn a_copied_block_pastes_over_a_block_row_by_row() {
    let mut session = clipboard_session(&["abcd", "efgh", "ijkl"]);
    press_ctrl(&mut session, 'v');
    type_keys(&mut session, "jly");
    let written = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "jl");
    press_ctrl(&mut session, 'v');
    type_keys(&mut session, "jlp");
    answer_paste(&mut session, &written);

    assert_eq!(session.buffer().to_string(), "abcd\neabh\niefl\n");
}

#[test]
fn a_clipboard_write_that_a_signal_ended_reports_the_failure() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    // A signal leaves no exit status, so the command reported no success.
    let signalled = ProcessOutput {
        status_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        truncated: false,
    };
    assert_eq!(
        session.apply_clipboard_result(Ok(signalled)),
        Redraw::Needed
    );
    assert!(
        message(&session).contains("register still holds the value"),
        "a proven failure still reaches the message line: {}",
        message(&session)
    );
}

#[test]
fn a_write_that_a_newer_write_displaced_reports_nothing() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    // The newer yank owns the clipboard, and the displaced write resolves from
    // internal state alone, so neither yank reports anything.
    type_keys(&mut session, "jyy");
    assert_eq!(message(&session), "");
    assert_eq!(clipboard_text(&mut session), "beta\n");
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output(""))),
        Redraw::Skipped
    );
    assert_eq!(message(&session), "");
}

#[test]
fn a_failed_clipboard_read_falls_back_to_the_internal_register() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("alpha\n")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    // A refused submission is the same expected runtime state as a failed
    // command, so the paste still applies the internal register.
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Refused));
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn a_clipboard_paste_under_a_search_renders_the_next_frame() {
    let mut session = clipboard_session(&[
        "first target",
        "second target",
        "third target",
        "fourth target",
        "fifth target",
    ]);
    type_keys(&mut session, "/target");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "ggVGp");
    let _ = clipboard_text(&mut session);

    let _ = session.apply_clipboard_result(Ok(clipboard_output("one\ntwo\nthree\nfour\n")));

    // The frame reads the matches from the text that it shows.
    let _ = draw(&session);
    assert!(session.visible().search.is_some());
}

#[test]
fn a_kvim_yank_pastes_with_the_shape_that_it_recorded() {
    let mut session = clipboard_session(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert_eq!(clipboard_text(&mut session), "alpha\n");
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    // The clipboard still holds the text that kvim wrote, so the recorded
    // linewise shape applies. See `docs/clipboard.md`.
    let _ = session.apply_clipboard_result(Ok(clipboard_output("alpha\n")));
    assert_eq!(session.buffer().to_string(), "alpha\nalpha\nbeta\n");
}

#[test]
fn an_external_copy_pastes_characterwise() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("gamma")));
    assert_eq!(
        session.buffer().to_string(),
        "agammalpha\n",
        "text that kvim never wrote is characterwise"
    );
}

#[test]
fn an_external_copy_that_ends_with_a_line_ending_pastes_linewise() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("gamma\n")));
    assert_eq!(session.buffer().to_string(), "alpha\ngamma\n");
}

#[test]
fn an_oversized_clipboard_value_never_reaches_the_register() {
    let mut session = clipboard_session(&["alpha"]);
    type_keys(&mut session, "yy");
    let _ = clipboard_text(&mut session);
    let _ = session.apply_clipboard_result(Ok(clipboard_output("")));

    type_keys(&mut session, "p");
    let _ = clipboard_text(&mut session);
    let oversized = "b".repeat(COPIED_TEXT_BYTES_MAX + 1);
    let _ = session.apply_clipboard_result(Ok(clipboard_output(&oversized)));
    assert_eq!(
        message(&session),
        "the system clipboard holds more than 20 MiB; kvim used its own last copy"
    );
    assert_eq!(
        session.buffer().to_string(),
        "alpha\nalpha\n",
        "the paste falls back to the internal register"
    );
}

#[test]
fn a_missing_clipboard_command_is_reported_once_for_each_session() {
    // A session without an injected clipboard reaches no command at all, which
    // is the supported state of a host without a clipboard tool.
    let mut session = with_text(&["alpha", "beta"]);
    type_keys(&mut session, "yy");
    assert!(
        message(&session).contains("no system clipboard command"),
        "the first operation names the missing command: {}",
        message(&session)
    );
    assert!(
        session.take_clipboard_request().is_none(),
        "a host without a command runs none"
    );

    type_keys(&mut session, "yy");
    assert_eq!(
        message(&session),
        "",
        "the missing command is reported once for each session"
    );
}

#[test]
fn a_clipboard_output_without_a_pending_operation_changes_nothing() {
    let mut session = clipboard_session(&["alpha"]);
    assert_eq!(
        session.apply_clipboard_result(Ok(clipboard_output("gamma"))),
        Redraw::Skipped,
        "an output that no operation waits for is obsolete"
    );
    assert_eq!(session.buffer().to_string(), "alpha\n");
    assert_eq!(message(&session), "");
}

#[test]
fn later_keys_wait_for_the_paste_and_run_in_order() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGox");
    press_code(&mut session, KeyCode::Esc);
    run_held(&mut session);
    assert_eq!(
        session.buffer().to_string(),
        "alpha\nbeta\n",
        "nothing runs while the read waits"
    );

    answer_paste(&mut session, "clip\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\nclip\nbeta\nx\n");
}

#[test]
fn a_held_count_and_key_sequence_keep_their_meaning() {
    let mut session = yanked_session(&["a", "b", "c", "d"]);

    type_keys(&mut session, "pgg2dd");
    answer_paste(&mut session, "clip\n");
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "b\nc\nd\n");
}

#[test]
fn a_failed_read_pastes_the_register_and_releases_the_keys() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGdd");
    let _ = session.take_clipboard_request();
    let _ = session.apply_clipboard_result(Err(ClipboardFailure::Cancelled));
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nalpha\n");
}

#[test]
fn an_abandoned_read_releases_the_keys() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGdd");
    let _ = session.abandon_clipboard();
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nalpha\n");
}

#[test]
fn a_full_hold_ignores_further_keys_and_says_so() {
    let mut session = yanked_session(&["alpha"]);
    press(&mut session, 'p');
    for _ in 0..HELD_INPUTS_MAX - 2 {
        press(&mut session, 'l');
    }
    type_keys(&mut session, "dd");
    assert_ne!(
        message(&session),
        HELD_INPUT_FULL_NOTE,
        "the queue is only full now"
    );

    type_keys(&mut session, "yyp");
    assert_eq!(message(&session), HELD_INPUT_FULL_NOTE);

    answer_paste(&mut session, "clip\n");
    run_held(&mut session);
    assert_eq!(
        session.buffer().to_string(),
        "alpha\n",
        "the last held key runs and the ignored ones do not"
    );
}

#[test]
fn a_second_paste_inside_the_held_input_waits_for_its_own_read() {
    let mut session = yanked_session(&["alpha"]);

    type_keys(&mut session, "ppGdd");
    answer_paste(&mut session, "one\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\none\n");

    answer_paste(&mut session, "two\n");
    run_held(&mut session);
    assert_eq!(session.buffer().to_string(), "alpha\none\n");
}

#[test]
fn a_held_paste_after_a_held_yank_takes_the_register() {
    let mut session = yanked_session(&["alpha", "beta"]);

    type_keys(&mut session, "pGyyp");
    answer_paste(&mut session, "clip\n");
    run_held(&mut session);

    assert_eq!(session.buffer().to_string(), "alpha\nclip\nbeta\nbeta\n");
    assert_eq!(
        clipboard_text(&mut session),
        "beta\n",
        "the held yank still reaches the system clipboard"
    );
}

#[test]
fn a_resize_does_not_wait_for_a_paste() {
    let mut session = yanked_session(&["alpha"]);
    press(&mut session, 'p');

    let redraw = session.handle_event(
        TerminalEvent::Resize {
            columns: 30,
            rows: 8,
        },
        NOW,
    );

    assert_eq!(redraw, Redraw::Needed);
}

#[test]
fn a_named_register_carries_a_yank_to_a_paste() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "alpha\nbeta\n");

    // `"ayy` on the first line, then `"ap` on the second one.
    type_keys(&mut session, "gg\"ayy");
    type_keys(&mut session, "j\"ap");
    assert_eq!(session.buffer().to_string(), "alpha\nbeta\nalpha\n");
}

#[test]
fn the_black_hole_register_keeps_the_yanked_value() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    press_code(&mut session, KeyCode::Esc);

    // `yy` on the first line, then `"_dd` on the same line.
    type_keys(&mut session, "ggyy");
    type_keys(&mut session, "\"_dd");
    assert_eq!(session.buffer().to_string(), "beta\n");

    // The yanked line survived the delete, so `p` pastes it again.
    type_keys(&mut session, "p");
    assert_eq!(session.buffer().to_string(), "beta\nalpha\n");
}

#[test]
fn a_paste_lands_in_the_buffer_of_its_key() {
    let directory = TempDir::new("origin-paste-buffer");
    directory.write("new.txt", "new\n");
    let mut session =
        file_session(&directory.path).with_session_clipboard(SessionClipboard::deferred());
    let scratch = session.active();

    // A definition answer opens a file while the paste waits for the clipboard.
    press(&mut session, 'p');
    let path = WorktreeRelativePath::new("new.txt").expect("a relative path");
    let _ = session.open_now(kvim_workspace::FilePath::Contained(path), None);
    run_file_request(&mut session);
    assert_ne!(session.active(), scratch);
    answer_paste(&mut session, "clip\n");

    assert_eq!(session.buffer().to_string(), "new\n");
    assert_eq!(text_of(&session, scratch), "\nclip\n");
}
