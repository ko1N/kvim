//! Tests for the prompt line of the session.

use kvim_input::{Mode, PromptKind, TreePrompt};
use kvim_terminal::KeyCode;

use crate::session::types::{Redraw, RunState};

use super::*;
use crate::session::test_support::*;

#[test]
fn a_paste_block_reaches_the_open_prompt_line() {
    let mut session = session(60, 20);
    press(&mut session, ':');

    let _ = paste(&mut session, "write");

    assert_eq!(prompt_text(&session), "write");
}

#[test]
fn a_cancelled_prompt_runs_no_command_and_gives_input_back_to_the_registry() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    // The prompt owns input, so `q` becomes prompt text instead of a command.
    type_keys(&mut session, "q");
    assert_eq!(session.run_state(), RunState::Running);
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.run_state(),
        RunState::Running,
        "a cancelled command line never runs its line"
    );
    assert_eq!(session.mode(), Mode::Normal);
    press(&mut session, 'i');
    assert_eq!(
        session.mode(),
        Mode::Insert,
        "the registry owns input again"
    );
}

#[test]
fn a_backspace_on_the_empty_prompt_closes_it() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "q");
    press_code(&mut session, KeyCode::Backspace);
    press_code(&mut session, KeyCode::Backspace);
    // The prompt is closed, so the next key reaches the registry again.
    press(&mut session, 'i');
    assert_eq!(session.mode(), Mode::Insert);
}

#[test]
fn backspace_keeps_an_empty_rename_prompt_open_for_a_replacement_name() {
    let mut session = session(40, 10);
    session.open_prompt(PromptKind::Tree(TreePrompt::Rename));

    assert_eq!(prompt_text(&session), "");
    assert_eq!(
        press_code(&mut session, KeyCode::Backspace),
        Redraw::Skipped
    );
    assert!(
        session.visible().prompt.is_some(),
        "rename remains open after backspace reaches the empty line"
    );

    type_keys(&mut session, "replacement.txt");
    assert_eq!(prompt_text(&session), "replacement.txt");
    press_code(&mut session, KeyCode::Esc);
    assert!(
        session.visible().prompt.is_none(),
        "Escape still cancels rename"
    );
}

#[test]
fn the_control_w_chord_removes_one_word_from_the_prompt_line() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e ", "the chord removes one word");

    // The blanks between the cursor and the word go with the word, as they do
    // in Vim, in readline, and in every terminal shell.
    type_keys(&mut session, "write   ");
    assert_eq!(prompt_text(&session), "e write   ");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e ",
        "the trailing blanks go with the word"
    );
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "");

    // Unlike `Backspace`, the chord never closes the prompt, because a host can
    // bind `Ctrl-W` as its own prefix.
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Skipped);
    assert!(
        session.visible().prompt.is_some(),
        "the empty line keeps the prompt open"
    );
    assert_eq!(prompt_text(&session), "");
    // The prompt still owns input, so the next key writes text instead of
    // reaching the registry.
    press(&mut session, 'i');
    assert_eq!(session.mode(), Mode::Normal);
    assert_eq!(prompt_text(&session), "i");
}

#[test]
fn every_prompt_edit_moves_the_cursor_with_the_text() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    assert_eq!(
        prompt_cursor(&session),
        0,
        "an empty prompt opens with the cursor at the start"
    );

    type_keys(&mut session, "e write");
    assert_eq!(
        prompt_cursor(&session),
        7,
        "each insert steps the cursor over its own character"
    );

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(prompt_text(&session), "e writ");
    assert_eq!(prompt_cursor(&session), 6);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e ");
    assert_eq!(prompt_cursor(&session), 2);
}

#[test]
fn an_insert_writes_before_the_cursor_and_keeps_the_rest_of_the_line() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e main.rs");
    place_prompt_cursor(&mut session, 2);

    type_keys(&mut session, "src/");
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(
        prompt_cursor(&session),
        6,
        "the cursor stays after the written characters"
    );
}

#[test]
fn a_backspace_at_the_start_of_a_written_line_removes_nothing() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "quit");
    place_prompt_cursor(&mut session, 0);

    assert_eq!(
        press_code(&mut session, KeyCode::Backspace),
        Redraw::Skipped,
        "no character stands before the start of the line"
    );
    assert_eq!(prompt_text(&session), "quit");
    assert_eq!(prompt_cursor(&session), 0);
    assert!(
        session.visible().prompt.is_some(),
        "only the empty line closes the prompt"
    );
}

#[test]
fn a_word_delete_removes_the_word_before_the_cursor_alone() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    place_prompt_cursor(&mut session, 6);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e main.rs",
        "the text after the cursor stays"
    );
    assert_eq!(prompt_cursor(&session), 2);
}

#[test]
fn a_reader_corrects_the_start_of_a_long_line_and_keeps_the_end_of_it() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e srcc/main.rs");

    // `Home` reaches the start of the line, and the arrow keys walk to the
    // typing mistake without touching the name at the end.
    press_code(&mut session, KeyCode::Home);
    assert_eq!(prompt_cursor(&session), 0);
    for _ in 0..6 {
        press_code(&mut session, KeyCode::Right);
    }
    assert_eq!(prompt_cursor(&session), 6);

    assert_eq!(press_code(&mut session, KeyCode::Backspace), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "e src/main.rs",
        "the correction removed one character and kept the rest of the line"
    );
    assert_eq!(prompt_cursor(&session), 5);

    press_code(&mut session, KeyCode::End);
    assert_eq!(
        prompt_cursor(&session),
        13,
        "`End` returns to the end of the corrected line"
    );
}

#[test]
fn every_prompt_motion_stops_at_the_end_that_it_names() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");
    assert_eq!(prompt_cursor(&session), 13);

    // The line already ends where the cursor stands, so no forward motion
    // changes anything and none of them wraps to the start.
    assert_eq!(press_code(&mut session, KeyCode::Right), Redraw::Skipped);
    assert_eq!(press_code(&mut session, KeyCode::End), Redraw::Skipped);
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Skipped
    );
    assert_eq!(prompt_cursor(&session), 13);

    // The word motion lands where the word delete cuts, so both keys name the
    // same two words.
    assert_eq!(press_ctrl_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(press_ctrl_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 0);

    // The start of the line stops every backward motion in the same way.
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Left),
        Redraw::Skipped
    );
    assert_eq!(press_code(&mut session, KeyCode::Left), Redraw::Skipped);
    assert_eq!(press_code(&mut session, KeyCode::Home), Redraw::Skipped);
    assert_eq!(prompt_cursor(&session), 0);
    assert_eq!(
        prompt_text(&session),
        "e src/main.rs",
        "no motion changes the text of the line"
    );

    // The forward word motion returns over the same two words.
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Needed
    );
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(
        press_ctrl_code(&mut session, KeyCode::Right),
        Redraw::Needed
    );
    assert_eq!(prompt_cursor(&session), 13);

    // One character forward and one character back reach the same neighbours.
    assert_eq!(press_code(&mut session, KeyCode::Left), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 12);
    assert_eq!(press_code(&mut session, KeyCode::Right), Redraw::Needed);
    assert_eq!(prompt_cursor(&session), 13);
}

#[test]
fn a_word_delete_after_a_motion_removes_the_word_before_the_moved_position() {
    let mut session = session(60, 10);
    press(&mut session, ':');
    type_keys(&mut session, "e src/main.rs");

    press_ctrl_code(&mut session, KeyCode::Left);
    assert_eq!(prompt_cursor(&session), 2);
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "src/main.rs",
        "the delete removed the command word and kept the path after the cursor"
    );
    assert_eq!(prompt_cursor(&session), 0);
}

#[test]
fn the_prompt_cursor_counts_characters_and_not_bytes() {
    let mut session = session(40, 10);
    press(&mut session, ':');
    type_keys(&mut session, "eä語");
    assert_eq!(
        prompt_cursor(&session),
        3,
        "three characters stand before the cursor, and six bytes"
    );

    place_prompt_cursor(&mut session, 1);
    type_keys(&mut session, "ß");
    assert_eq!(prompt_text(&session), "eßä語");
    assert_eq!(prompt_cursor(&session), 2);

    press_code(&mut session, KeyCode::Backspace);
    assert_eq!(prompt_text(&session), "eä語");
    assert_eq!(prompt_cursor(&session), 1);

    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        prompt_text(&session),
        "ä語",
        "the word delete stops at the cursor as well"
    );
    assert_eq!(prompt_cursor(&session), 0);
}

#[test]
fn the_rename_seed_does_not_panic_for_a_name_with_no_stem() {
    // A submitted rename to `.` or `..` is later refused, but the seed
    // builds before any check runs, so it must still open without a panic.
    // The filesystem refuses to hold an entry literally named `.` or `..`,
    // so this test calls the constructor directly instead of driving it
    // through a real rename key over a real entry.
    for name in [".", ".."] {
        let seed = PromptSeed::before_extension(name.to_owned());
        assert_eq!(
            seed.cursor,
            name.chars().count(),
            "a name with no stem places the cursor at its end"
        );
    }
}

#[test]
fn every_prompt_but_rename_still_opens_with_the_cursor_after_its_text() {
    // `Session::prompt_seed` answers every other prompt kind with the same
    // catch-all arm, so one representative of it, driven through the command
    // line and the search prompt, stands for the rest; each specific prompt
    // kind keeps its own dedicated coverage elsewhere.
    let mut session = session(60, 10);
    press(&mut session, ':');
    assert_eq!(prompt_cursor(&session), 0, "the command line opens empty");
    press_code(&mut session, KeyCode::Esc);

    press(&mut session, '/');
    assert_eq!(prompt_cursor(&session), 0, "the search prompt opens empty");
}

#[test]
fn a_pasted_line_break_never_enters_a_prompt_or_accepts_it() {
    each_prompt(|name, session| {
        let kind = session.prompt.line.as_ref().map(|prompt| prompt.kind);
        let seed = prompt_text(session);
        let cursor = session
            .prompt
            .line
            .as_ref()
            .map_or(0, |prompt| prompt.line.cursor_offset());

        let _ = paste(session, "\nq!\n");
        assert_eq!(prompt_text(session), seed, "{name}: a leading break");
        let _ = paste(session, "q!\nwq\n");

        let mut expected = seed.clone();
        expected.insert_str(cursor, "q!");
        assert_eq!(prompt_text(session), expected, "{name}");
        assert_eq!(
            session.prompt.line.as_ref().map(|prompt| prompt.kind),
            kind,
            "{name}"
        );
        assert_eq!(session.run_state(), RunState::Running, "{name}");
        assert!(session.take_file_request().is_none(), "{name}");
        let _ = draw(session);
    });
}

#[test]
fn a_prompt_survives_every_resize() {
    each_prompt(|name, session| {
        let _ = paste(session, "a\tb");
        let text = prompt_text(session);
        for (columns, rows) in [(20, 6), (2, 2), (1, 1), (0, 0), (1, 24), (80, 24)] {
            resize(session, columns, rows);
            if columns > 0 && rows > 0 {
                let _ = draw(session);
            }
        }
        assert_eq!(prompt_text(session), text, "{name}");
    });
}
