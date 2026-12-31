//! Tests for the close of a window, the quit of the editor, and the unload of a buffer.

use kvim_input::{Command, Mode};
use kvim_path::WorktreeRelativePath;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::test_support::*;

#[test]
fn a_window_command_changes_the_tree_and_the_last_close_ends_the_session() {
    let mut session = session(80, 20);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.run_state(), RunState::Running);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('q'))), NOW);
    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(session.run_state(), RunState::Running);

    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('q'))), NOW);
    assert_eq!(
        session.run_state(),
        RunState::Finished,
        "closing the last window ends the editor"
    );
}

#[test]
fn the_forced_quit_command_asks_nothing_and_ends_the_editor() {
    let mut session = modified_session();

    run_command(&mut session, "q!");

    assert_eq!(question(&session), "", "`:q!` asks nothing");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_quit_of_a_buffer_without_unsaved_changes_asks_nothing() {
    let mut session = session(60, 12);
    assert!(!session.buffer().is_modified());

    run_command(&mut session, "q");

    assert_eq!(
        question(&session),
        "",
        "a quit that destroys nothing asks nothing"
    );
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn write_quit_saves_the_buffer_and_then_ends_the_editor() {
    let directory = TempDir::new("session-write-quit");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path.clone());
    run_file_request(&mut session);
    press(&mut session, 'i');
    type_keys(&mut session, "two ");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, ':');
    type_keys(&mut session, "wq");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(
        question(&session),
        "",
        "the save keeps every change, so `:wq` asks nothing"
    );
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "the editor waits for the save result"
    );
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "two one\n"
    );
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn space_x_unloads_a_clean_buffer_and_refuses_a_dirty_buffer() {
    let directory = TempDir::new("session-unload");
    let path = directory.write("main.rs", "one\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    let loaded = session.active();

    // Insert mode records one transaction for each key, so one undo reverses
    // one character.
    press(&mut session, 'i');
    type_keys(&mut session, "z");
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, " x");
    assert_eq!(session.active(), loaded, "a dirty buffer stays loaded");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );

    press(&mut session, 'u');
    assert!(!session.buffer().is_modified());
    type_keys(&mut session, " x");
    assert_ne!(session.active(), loaded);
    assert_eq!(session.buffers().len(), 1);
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(session.active()),
        "the window follows the unload"
    );
}

#[test]
fn space_x_closes_the_other_windows_that_show_the_buffer() {
    let directory = TempDir::new("session-unload-splits");
    let path = directory.write("first.rs", "one\n");
    directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);
    // The startup open replaces the construction scratch, so the second
    // buffer is the only one that can take over.
    let _ = session.open_initial(WorktreeRelativePath::new("second.rs").unwrap());
    run_file_request(&mut session);
    let second = session.active();
    let first = open_file(&mut session, path);
    assert_eq!(session.buffers().len(), 2);
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.active(), first);

    type_keys(&mut session, " x");

    assert!(session.buffers().get(first).is_none(), "the buffer is gone");
    assert_eq!(
        session.windows().window_count(),
        1,
        "the other split closed"
    );
    assert_eq!(session.active(), second);
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(second),
        "the remaining window shows the second buffer"
    );
    assert_eq!(session.run_state(), RunState::Running);
}

#[test]
fn space_x_shows_the_most_recently_used_buffer_and_skips_unloaded_ones() {
    let directory = TempDir::new("session-unload-recent");
    let first_path = directory.write("a.rs", "a\n");
    let second_path = directory.write("b.rs", "b\n");
    let third_path = directory.write("c.rs", "c\n");
    let mut session = file_session(&directory.path);
    // The construction scratch stays loaded with the lowest identity, so the
    // old lowest-identity rule would pick it.
    let a = open_file(&mut session, first_path);
    let b = open_file(&mut session, second_path);
    let c = open_file(&mut session, third_path);
    let _ = session.switch_to(a);
    let _ = session.switch_to(c);
    let _ = session.switch_to(b);

    type_keys(&mut session, " x");
    assert_eq!(session.active(), c, "the previously used buffer follows");

    // The buffer before `c` was `b`, which is gone, so `a` follows now.
    type_keys(&mut session, " x");
    assert_eq!(session.active(), a, "an unloaded buffer is skipped");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(a)
    );
}

#[test]
fn the_close_keys_close_one_split_and_keep_the_buffer_loaded() {
    for close in [CloseKey::Leader, CloseKey::Control] {
        let directory = TempDir::new("session-close-split");
        let path = directory.write("first.rs", "one\n");
        let other = directory.write("second.rs", "two\n");
        let mut session = file_session(&directory.path);
        let _ = open_file(&mut session, other);
        // A second buffer stays loaded, so the buffer close would not end
        // the editor and would still remove the shown buffer.
        let buffer = open_file(&mut session, path);
        session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
        assert_eq!(session.windows().window_count(), 2);
        assert_eq!(session.active(), buffer);

        match close {
            CloseKey::Leader => {
                press(&mut session, ' ');
                press(&mut session, 'q');
            }
            CloseKey::Control => {
                press_ctrl(&mut session, 'q');
            }
        }

        assert_eq!(session.windows().window_count(), 1, "one window closed");
        assert_eq!(session.run_state(), RunState::Running);
        assert!(session.buffers().get(buffer).is_some(), "the buffer stays");
        assert_eq!(
            session.windows().buffer(session.windows().focused_window()),
            Some(buffer),
            "the remaining window still shows the buffer"
        );
    }
}

#[test]
fn close_buffer_removes_one_of_several_buffers_and_moves_its_windows() {
    let directory = TempDir::new("session-close-buffer");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _first = open_file(&mut session, first_path);
    let second = open_file(&mut session, second_path);
    assert_eq!(session.active(), second);
    let loaded = session.buffers().len();

    let _ = session.apply_command(Command::CloseBuffer, None, None, NOW);
    assert!(
        session.buffers().get(second).is_none(),
        "the closed buffer left the list"
    );
    assert_eq!(
        session.buffers().len(),
        loaded - 1,
        "no buffer took its place"
    );
    assert_ne!(session.active(), second, "the close falls back to another");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(session.active()),
        "every window follows the close"
    );
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "another buffer stays loaded, so the editor keeps running"
    );
}

#[test]
fn close_buffer_ends_the_editor_on_the_last_buffer_and_unload_keeps_it_open() {
    let directory = TempDir::new("session-close-last-buffer");

    // A fresh session holds its scratch buffer alone, so both commands act on
    // the last loaded buffer here.
    let mut unloading = file_session(&directory.path);
    assert_eq!(unloading.buffers().len(), 1);
    let scratch = unloading.active();
    let _ = unloading.apply_command(Command::UnloadBuffer, None, None, NOW);
    assert_ne!(
        unloading.active(),
        scratch,
        "a new scratch buffer took over"
    );
    assert_eq!(unloading.buffers().len(), 1);
    assert_eq!(
        unloading.run_state(),
        RunState::Running,
        "an unload never ends the editor"
    );

    // Closing the last buffer ends the editor, as Neovim's `:q` does.
    let mut closing = file_session(&directory.path);
    assert_eq!(closing.buffers().len(), 1);
    let _ = closing.apply_command(Command::CloseBuffer, None, None, NOW);
    assert_eq!(closing.run_state(), RunState::Finished);
}

#[test]
fn close_buffer_refuses_a_modified_buffer_while_another_stays_loaded() {
    let directory = TempDir::new("session-close-dirty-buffer");
    let first_path = directory.write("first.rs", "one\n");
    let second_path = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    let _ = open_file(&mut session, first_path);
    let second = open_file(&mut session, second_path);

    press(&mut session, 'i');
    type_keys(&mut session, "z");
    press_code(&mut session, KeyCode::Esc);
    assert!(session.active_buffer().is_modified());

    let _ = session.apply_command(Command::CloseBuffer, None, None, NOW);
    assert_eq!(session.active(), second, "a dirty buffer stays loaded");
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
}

#[test]
fn save_and_close_writes_the_file_then_closes_one_split_and_keeps_the_buffer() {
    let directory = TempDir::new("session-save-and-close");
    let path = directory.write("first.rs", "one\n");
    let mut session = file_session(&directory.path);
    let _ = open_file(&mut session, directory.write("second.rs", "two\n"));
    let buffer = open_file(&mut session, path.clone());

    // A second window shows the same buffer. The second loaded buffer keeps
    // the buffer close from ending the editor.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Enter)), NOW);
    assert_eq!(session.windows().window_count(), 2);
    modify_active_buffer(&mut session);

    press(&mut session, ' ');
    press(&mut session, 'w');
    press(&mut session, 'q');
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(&path).expect("the file exists"),
        "zone\n",
        "the save reached the file before the close"
    );
    assert_eq!(session.windows().window_count(), 1, "one window closed");
    assert_eq!(session.run_state(), RunState::Running);
    assert!(session.buffers().get(buffer).is_some(), "the buffer stays");
    assert_eq!(
        session.windows().buffer(session.windows().focused_window()),
        Some(buffer),
        "the remaining window still shows the buffer"
    );
    assert!(!session.active_buffer().is_modified());
}

#[test]
fn quit_refuses_for_a_hidden_buffer_and_shows_it() {
    let (_directory, mut session, a, b) = two_files("quit-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);

    run_command(&mut session, "q");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
}

#[test]
fn quit_and_quit_all_name_the_focused_buffer_before_older_hidden_ones() {
    let (_directory, mut session, a, b) = two_files("quit-order");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q");

    assert_eq!(shown(&session), b);
    assert!(message(&session).starts_with("b.txt "));
    assert!(dirty(&session, a));
}

#[test]
fn a_window_close_moves_the_keys_to_the_visible_buffer() {
    for close in ["q", "space", "control"] {
        let (_directory, mut session, a, b) = two_files("quit-split-focus");
        mark(&mut session, "A");
        split(&mut session);
        let _ = session.switch_to(b);

        match close {
            "q" => run_command(&mut session, "q"),
            "space" => type_keys(&mut session, " q"),
            _ => {
                press_ctrl(&mut session, 'q');
            }
        }
        assert_eq!(session.windows().window_count(), 1, "{close}");
        assert_eq!(message(&session), "", "{close} closes without a message");
        assert_eq!(shown(&session), a, "{close}");

        mark(&mut session, "Z");
        assert_eq!(text_of(&session, a), "ZAalpha\n", "{close}");
        assert_eq!(text_of(&session, b), "beta\n", "{close}");
    }
}

#[test]
fn forced_quit_in_a_split_reads_the_file_of_a_buffer_that_no_window_shows() {
    let (_directory, mut session, a, b) = two_files("quit-discard-split");
    mark(&mut session, "A");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
    assert!(dirty(&session, a), "the visible buffer keeps its changes");
}

#[test]
fn forced_quit_keeps_the_changes_that_another_window_shows() {
    let (_directory, mut session, a, _b) = two_files("quit-discard-shared");
    mark(&mut session, "A");
    split(&mut session);

    run_command(&mut session, "q!");

    assert!(session.take_file_request().is_none(), "nothing is read");
    assert_eq!(text_of(&session, a), "Aalpha\n");
    assert!(dirty(&session, a));
}

#[test]
fn forced_quit_empties_a_buffer_without_a_file_name() {
    let mut session = modified_session();
    let scratch = session.active();
    split(&mut session);
    let _ = session.open_log();

    let _ = session.switch_to(scratch);
    let other = session
        .windows()
        .window_ids()
        .into_iter()
        .find(|window| *window != session.windows().focused_window())
        .expect("the split holds two windows");
    let log = session
        .buffers()
        .ids()
        .into_iter()
        .find(|id| *id != scratch)
        .expect("the log buffer is loaded");
    assert!(session.windows.set_buffer(other, log));

    run_command(&mut session, "q!");

    assert_eq!(text_of(&session, scratch), EMPTY_TEXT);
    assert!(!dirty(&session, scratch));
}

#[test]
fn each_forced_quit_discards_one_buffer_until_the_editor_ends() {
    let (_directory, mut session, a, b) = two_files("quit-discard-twice");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
    run_file_request(&mut session);
    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
    assert_eq!(message(&session), REFUSAL_A, "the read reports nothing");

    run_command(&mut session, "q!");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn a_second_forced_quit_runs_after_the_read_of_the_first_one() {
    let (_directory, mut session, _a, b) = two_files("quit-discard-early");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "q!");
    run_command(&mut session, "q!");
    assert_eq!(session.run_state(), RunState::Running);

    run_file_request(&mut session);
    run_held(&mut session);
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn forced_quit_reads_after_the_running_file_operation() {
    let (_directory, mut session, a, b) = two_files("quit-discard-queued");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    let _ = session.switch_to(a);
    mark(&mut session, "A");
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let save = session.take_file_request().expect("the save was queued");
    let _ = session.switch_to(b);

    run_command(&mut session, "q!");
    assert!(session.take_file_request().is_none(), "the save still runs");
    let _ = session.apply_file_result(save.run());
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), "beta\n");
    assert!(!dirty(&session, b));
}

#[test]
fn a_failed_read_keeps_a_discarded_buffer_modified() {
    let (directory, mut session, a, b) = two_files("quit-discard-failed");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    std::fs::write(directory.join("b.txt"), [0xff, 0xfe, 0x00])
        .expect("the test makes the file unreadable as text");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), "Bbeta\n");
    assert!(dirty(&session, b), "the old text never shows as saved");
    assert!(message(&session).starts_with("cannot reload: "));
    run_command(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    assert_ne!(shown(&session), a);
}

#[test]
fn forced_quit_empties_a_buffer_whose_file_is_gone() {
    let (directory, mut session, _a, b) = two_files("quit-discard-gone");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");
    std::fs::remove_file(directory.join("b.txt")).expect("the test removes the file");

    run_command(&mut session, "q!");
    run_file_request(&mut session);

    assert_eq!(text_of(&session, b), EMPTY_TEXT);
    assert!(!dirty(&session, b));
}

#[test]
fn quit_all_focuses_the_window_that_shows_the_unsaved_buffer() {
    let (_directory, mut session, a, b) = two_files("quit-all-focus");
    mark(&mut session, "A");
    let first = session.windows().focused_window();
    split(&mut session);
    let _ = session.switch_to(b);

    run_command(&mut session, "qa");

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(session.windows().focused_window(), first);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_ALL_A);
}

#[test]
fn quit_all_shows_a_hidden_unsaved_buffer_in_the_focused_window() {
    let (_directory, mut session, a, b) = two_files("quit-all-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    let focused = split(&mut session);

    run_command(&mut session, "qa");

    assert_eq!(session.windows().focused_window(), focused);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_ALL_A);

    run_command(&mut session, "qa!");
    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn quit_all_names_a_buffer_without_a_file_name() {
    let mut session = modified_session();

    run_command(&mut session, "qa");

    assert_eq!(
        message(&session),
        "[Scratch] holds unsaved changes; save it with :w <path> or discard every change with :qa!"
    );
}

#[test]
fn quit_all_without_unsaved_changes_ends_the_editor() {
    let (_directory, mut session, _a, _b) = two_files("quit-all-clean");
    split(&mut session);

    run_command(&mut session, "qa");

    assert_eq!(session.run_state(), RunState::Finished);
}

#[test]
fn write_quit_in_one_window_refuses_for_another_unsaved_buffer() {
    let (directory, mut session, a, b) = two_files("write-quit-hidden");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(
        std::fs::read_to_string(directory.join("b.txt")).expect("the file exists"),
        "Bbeta\n"
    );
    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(message(&session), REFUSAL_A);
}

#[test]
fn write_quit_in_a_split_moves_the_keys_to_the_visible_buffer() {
    let (_directory, mut session, a, b) = two_files("write-quit-split");
    split(&mut session);
    let _ = session.switch_to(b);
    mark(&mut session, "B");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 1);
    assert_eq!(shown(&session), a);
    mark(&mut session, "Z");
    assert_eq!(text_of(&session, a), "Zalpha\n");
    assert_eq!(text_of(&session, b), "Bbeta\n");
}

#[test]
fn write_quit_over_a_changed_file_closes_nothing() {
    let (directory, mut session, a, _b) = two_files("write-quit-conflict");
    split(&mut session);
    mark(&mut session, "A");
    std::fs::write(directory.join("a.txt"), "another program\n").expect("the test writes");

    run_command(&mut session, "wq");
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 2);
    assert!(dirty(&session, a));
}

#[test]
fn a_close_key_keeps_insert_mode_and_ends_a_selection() {
    for (keys, expected) in [("i", Mode::Insert), ("v", Mode::Normal)] {
        for same_buffer in [true, false] {
            let (_directory, mut session, a, b) = two_files("close-key-mode");
            split(&mut session);
            if !same_buffer {
                let _ = session.switch_to(b);
            }
            type_keys(&mut session, keys);

            press_ctrl(&mut session, 'q');

            assert_eq!(session.windows().window_count(), 1);
            assert_eq!(shown(&session), a);
            assert_eq!(session.mode(), expected, "{keys} {same_buffer}");
            assert_eq!(session.selection(), None);
        }
    }
}

#[test]
fn a_refused_close_key_keeps_insert_mode_on_the_shown_buffer() {
    let (_directory, mut session, a, b) = two_files("close-key-refused");
    mark(&mut session, "A");
    let _ = session.switch_to(b);
    press(&mut session, 'i');

    press_ctrl(&mut session, 'q');

    assert_eq!(session.run_state(), RunState::Running);
    assert_eq!(shown(&session), a);
    assert_eq!(session.mode(), Mode::Insert);
    press(&mut session, 'Z');
    assert!(text_of(&session, a).contains('Z'));
    assert_eq!(text_of(&session, b), "beta\n");
}

#[test]
fn a_close_in_nested_splits_moves_the_keys_to_the_neighbor_before() {
    let (directory, mut session, a, b) = two_files("close-nested");
    let c_path = directory.write("c.txt", "gamma\n");
    let c = open_file(&mut session, c_path);
    let _ = session.switch_to(a);
    // A row of two, whose right member is a column of two.
    split(&mut session);
    let _ = session.switch_to(b);
    let _ = session.apply_command(Command::SplitInverseAdaptive, None, None, NOW);
    assert_eq!(session.windows().window_count(), 3);
    let _ = session.switch_to(c);

    run_command(&mut session, "q");
    assert_eq!(shown(&session), b, "the neighbor above takes the focus");
    run_command(&mut session, "q");
    assert_eq!(
        shown(&session),
        a,
        "the neighbor to the left takes the focus"
    );
    mark(&mut session, "Z");
    assert_eq!(text_of(&session, a), "Zalpha\n");
}

#[test]
fn write_quit_closes_the_window_that_asked_and_keeps_the_focus() {
    let (directory, mut session, a, b) = two_files("origin-write-quit");
    let left = session.windows().focused_window();
    let _ = session.switch_to(a);
    let right = split(&mut session);
    let _ = session.switch_to(b);
    let _ = session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('h'))), NOW);
    assert_eq!(session.windows().focused_window(), left);
    mark(&mut session, "A");

    run_command(&mut session, "wq");
    let _ = session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('l'))), NOW);
    run_file_request(&mut session);

    assert_eq!(session.windows().window_ids(), vec![right]);
    assert_eq!(shown(&session), b);
    assert!(read(&directory, "a.txt").contains('A'));
}

#[test]
fn write_quit_keeps_a_window_that_shows_another_buffer_now() {
    let (directory, mut session, a, b) = two_files("origin-write-quit-switched");
    let _ = session.switch_to(a);
    split(&mut session);
    mark(&mut session, "A");

    run_command(&mut session, "wq");
    let _ = session.switch_to(b);
    run_file_request(&mut session);

    assert_eq!(session.windows().window_count(), 2);
    assert_eq!(shown(&session), b);
    assert!(read(&directory, "a.txt").contains('A'));
}

#[test]
fn an_unload_in_a_small_layout_closes_the_hidden_window_and_keeps_the_focused_one() {
    let (_directory, _path, mut session) = opened_file("session-unload-hidden", "a.txt", "a\n");
    press_ctrl_code(&mut session, KeyCode::Enter);
    let focused = session.windows().focused_window();
    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: 12,
            rows: 6,
        },
        NOW,
    );
    assert_eq!(session.windows().layout().regions().len(), 1);

    type_keys(&mut session, " x");

    assert_eq!(session.windows().window_ids(), [focused]);
    let _ = draw(&session);
}

#[test]
fn a_write_quit_to_a_path_writes_the_copy_and_then_acts_as_quit() {
    // Whether the window is split, and the state after the command.
    for (split, state) in [(true, RunState::Running), (false, RunState::Running)] {
        let (directory, mut session) = write_to_session("write-quit-copy");
        if split {
            let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
        }

        run_command(&mut session, "wq c.txt");
        settle_saves(&mut session);

        assert_eq!(read(&directory, "c.txt"), "xalpha\n", "split {split}");
        assert_eq!(session.run_state(), state, "split {split}");
        assert_eq!(session.windows().window_count(), 1, "split {split}");
        assert!(session.buffer().is_modified(), "split {split}");
    }
}

#[test]
fn a_cancel_of_the_host_keeps_the_file_and_the_window() {
    let (directory, mut session) = hold_session("overwrite-cancel");
    type_an_edit(&mut session);
    // The answer no would close one of two windows, as `:q` does.
    let _ = session.apply_command(Command::SplitAdaptive, None, None, NOW);
    directory.write("a.txt", "changed outside\n");
    run_command(&mut session, "wq");
    run_file_request(&mut session);
    assert!(!question(&session).is_empty());

    let _ = session.cancel_pending(NOW);

    assert_eq!(question(&session), "");
    assert_eq!(session.windows().window_count(), 2);
    assert!(session.take_file_request().is_none());
    assert_eq!(read(&directory, "a.txt"), "changed outside\n");
}

#[test]
fn a_refused_unload_of_a_buffer_without_a_file_names_the_write_to_a_path() {
    let directory = TempDir::new("unload-unnamed");
    let mut session = file_session(&directory.path);
    type_an_edit(&mut session);

    type_keys(&mut session, " x");

    assert_eq!(
        message(&session),
        "the buffer holds unsaved changes; save it with :w <path> before the unload"
    );
}

#[test]
fn the_commands_that_write_and_quit_end_as_in_neovim() {
    let ended = |command, state, a, b| Ended {
        command,
        state,
        a,
        b,
    };
    for expected in [
        ended("wa", RunState::Running, "xalpha\n", "zbeta\n"),
        ended("wa!", RunState::Running, "xalpha\n", "zbeta\n"),
        ended("wqa", RunState::Finished, "xalpha\n", "zbeta\n"),
        ended("xa", RunState::Finished, "xalpha\n", "zbeta\n"),
        // Another buffer stays modified, so the close refuses.
        ended("x", RunState::Running, "xalpha\n", "beta\n"),
        ended("wq!", RunState::Running, "xalpha\n", "beta\n"),
    ] {
        let (directory, mut session, _, b) = two_files("write-and-quit");
        type_an_edit(&mut session);
        let a = session.active();
        let _ = session.switch_to(b);
        mark(&mut session, "z");
        let _ = session.switch_to(a);

        run_command(&mut session, expected.command);
        settle_saves(&mut session);

        let command = expected.command;
        assert_eq!(session.run_state(), expected.state, "{command}");
        assert_eq!(read(&directory, "a.txt"), expected.a, "{command}");
        assert_eq!(read(&directory, "b.txt"), expected.b, "{command}");
    }
}

#[test]
fn an_exit_writes_only_a_modified_buffer() {
    for (command, edit, disk) in [
        // An unmodified buffer writes nothing, even over a changed file.
        ("x", false, "changed outside\n"),
        ("x!", false, "changed outside\n"),
        ("x!", true, "xalpha\n"),
        ("wq!", true, "xalpha\n"),
        ("wq!", false, "alpha\n"),
    ] {
        let (directory, mut session) = hold_session("exit");
        if edit {
            type_an_edit(&mut session);
        }
        directory.write("a.txt", "changed outside\n");

        run_command(&mut session, command);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), RunState::Finished, "{command} {edit}");
        assert_eq!(read(&directory, "a.txt"), disk, "{command} {edit}");
    }
}

#[test]
fn a_write_quit_of_every_buffer_stays_when_the_user_keeps_a_file() {
    for (key, state, disk) in [
        ('y', RunState::Finished, "xalpha\n"),
        ('n', RunState::Running, "changed outside\n"),
    ] {
        let (directory, mut session) = asked_session("wqa-changed", "wqa");

        press(&mut session, key);
        settle_saves(&mut session);

        assert_eq!(session.run_state(), state, "{key}");
        assert_eq!(read(&directory, "a.txt"), disk, "{key}");
    }
}

#[test]
fn a_key_waits_for_the_write_of_every_buffer_that_quits() {
    let (directory, mut session) = hold_session("wqa-held");
    type_an_edit(&mut session);

    run_command(&mut session, "wqa");
    type_an_edit(&mut session);
    run_file_request(&mut session);
    run_held(&mut session);

    assert_eq!(session.run_state(), RunState::Finished);
    assert_eq!(read(&directory, "a.txt"), "xalpha\n");
    assert_eq!(session.buffer().to_string(), "xalpha\n");
}
