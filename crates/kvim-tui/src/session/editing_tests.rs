//! Tests for the text edits of the session.

use ratatui::layout::Rect;

use kvim_input::Mode;
use kvim_settings::EditorSettings;
use kvim_terminal::KeyCode;
use kvim_workspace::temp::TempDir;

use crate::buffer_view::{WINBAR_ROWS, gutter_cells};
use crate::session::test_root;

use super::*;
use crate::session::test_support::*;

#[test]
fn insert_mode_typing_reaches_the_buffer_including_digits() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    // A digit is buffer text in Insert mode, never a command count.
    type_keys(&mut session, "let x = 42;");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "y");
    assert_eq!(session.buffer().to_string(), "let x = 42;\ny\n");
    assert!(session.buffer().is_modified());

    // The same digit opens a count again after the mode returns to Normal.
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "2gg");
    assert_eq!(session.buffer().to_string(), "let x = 42;\ny\n");
}

#[test]
fn insert_mode_wires_enter_and_backspace_to_the_editor_entry_points() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "    alpha");

    // `Enter` copies the indent of the previous non-empty line.
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "beta");
    assert_eq!(session.buffer().to_string(), "    alpha\n    beta\n");

    // `Backspace` deletes one character at a time.
    for _ in 0..4 {
        press_code(&mut session, KeyCode::Backspace);
    }
    assert_eq!(session.buffer().to_string(), "    alpha\n    \n");

    // At column zero it joins the cursor line with the line above it.
    for _ in 0..5 {
        press_code(&mut session, KeyCode::Backspace);
    }
    assert_eq!(session.buffer().to_string(), "    alpha\n");
}

#[test]
fn insert_mode_wires_the_control_w_chord_to_the_word_delete() {
    let mut session = session(40, 10);
    press(&mut session, 'i');
    type_keys(&mut session, "alpha beta");
    assert_eq!(press_ctrl(&mut session, 'w'), Redraw::Needed);
    assert_eq!(
        session.buffer().to_string(),
        "alpha \n",
        "`Ctrl-W` reaches the word delete instead of no binding"
    );
}

#[test]
fn the_tab_key_follows_the_indent_settings() {
    let mut soft = session(40, 10);
    press(&mut soft, 'i');
    press_code(&mut soft, KeyCode::Tab);
    assert_eq!(soft.buffer().to_string(), "    \n");

    let mut settings = EditorSettings::default();
    settings.indent.expand_tab = false;
    let mut hard = Session::new(
        Rect::new(0, 0, 40, 10),
        settings,
        test_root(workspace_root()),
    );
    press(&mut hard, 'i');
    press_code(&mut hard, KeyCode::Tab);
    assert_eq!(hard.buffer().to_string(), "\t\n");
}

#[test]
fn one_paste_block_inserts_as_one_undo_unit() {
    // The terminal reports one bracketed paste as one event, so the editor
    // applies it as one edit transaction. A run of key presses would need one
    // undo for every character. See `docs/input-actions.md`.
    let mut session = with_text(&["alpha"]);
    press(&mut session, 'i');

    assert_eq!(paste(&mut session, "one two"), Redraw::Needed);
    assert_eq!(session.buffer().to_string(), "one twoalpha\n");

    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, "u");
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn a_paste_block_outside_insert_mode_changes_no_text() {
    // Normal mode owns no text fallback, so a paste block reaches no buffer.
    let mut session = with_text(&["alpha"]);

    assert_eq!(paste(&mut session, "one two"), Redraw::Skipped);
    assert_eq!(session.buffer().to_string(), "alpha\n");
}

#[test]
fn space_slash_toggles_the_line_comment_of_the_language_adapter() {
    let (_directory, mut session) = opened("main.rs", "fn main() {}\n");
    type_keys(&mut session, " /");
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");

    // The toggle is one transaction, so one undo reverses it.
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "fn main() {}\n");

    // A Visual Line selection toggles every selected line.
    let (_directory, mut session) = opened("pair.rs", "let a = 1;\nlet b = 2;\n");
    type_keys(&mut session, "Vj /");
    assert_eq!(
        session.buffer().to_string(),
        "// let a = 1;\n// let b = 2;\n"
    );
}

#[test]
fn a_comment_toggle_without_an_adapter_changes_nothing_and_reports_why() {
    let (_directory, mut session) = opened("notes.txt", "plain text\n");
    type_keys(&mut session, " /");
    assert_eq!(session.buffer().to_string(), "plain text\n");
    assert_eq!(
        message(&session),
        "no language adapter provides a line-comment token for this buffer"
    );
}

#[test]
fn the_syntax_indent_opens_a_line_one_level_deeper_inside_a_block() {
    let (_directory, mut session) = opened("block.rs", "fn main() {\n}\n");

    // Without a parse result the previous-line rule keeps column zero.
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "fn main() {\nx\n}\n");
    press(&mut session, 'u');
    press(&mut session, 'u');
    assert_eq!(session.buffer().to_string(), "fn main() {\n}\n");

    // With the accepted analysis the new line follows the syntax tree.
    run_analysis(&mut session);
    type_keys(&mut session, "gg");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "fn main() {\n    x\n}\n");

    // `Enter` reads the same rule, and a closing delimiter loses one level.
    run_analysis(&mut session);
    type_keys(&mut session, "A");
    press_code(&mut session, KeyCode::Enter);
    type_keys(&mut session, "y");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "fn main() {\n    x\n    y\n}\n"
    );
}

#[test]
fn the_language_adapter_declares_the_width_of_one_indent_level() {
    // Nix indents with two columns, while the settings tab width is four.
    let (_directory, mut session) = opened("one.nix", NESTED_ATTRIBUTE_SETS);
    run_analysis(&mut session);
    type_keys(&mut session, "gg");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "{\n  x\n  a = {\n    b = 1;\n  };\n}\n"
    );

    // Two levels take twice the width of the language.
    let (_directory, mut session) = opened("two.nix", NESTED_ATTRIBUTE_SETS);
    run_analysis(&mut session);
    type_keys(&mut session, "ggj");
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(
        session.buffer().to_string(),
        "{\n  a = {\n    x\n    b = 1;\n  };\n}\n"
    );
}

#[test]
fn a_new_line_after_the_last_binding_of_a_nix_let_body_takes_one_level() {
    let (_directory, mut session) = opened("home.nix", NIX_LET_MODULE);
    run_analysis(&mut session);

    // `G` reaches the closing brace of the file, and `k` reaches the `};` that
    // closes the last attribute set. The `let` spans that body, so counting the
    // level of the `let` as well would open the new line eight columns deep.
    type_keys(&mut session, "G");
    press(&mut session, 'k');
    press(&mut session, 'o');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);

    assert_eq!(
        session.buffer().to_string(),
        concat!(
            "{ config, pkgs, ... }:\n",
            "\n",
            "let\n",
            "  guard = 1;\n",
            "in\n",
            "{\n",
            "  xdg.configFile.\"keel\" = {\n",
            "    recursive = true;\n",
            "  };\n",
            "  x\n",
            "}\n",
        )
    );
}

#[test]
fn the_tab_key_takes_the_width_of_the_language_or_of_the_settings() {
    // Nix indents with two columns, while the settings tab width is four.
    let (_directory, mut session) = opened("tab.nix", "a = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "  a = 1;\n");

    // Rust indents with four columns.
    let (_directory, mut session) = opened("tab.rs", "let x = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "    let x = 1;\n");

    // A buffer that no adapter serves keeps the settings width.
    let (_directory, mut session) = opened("tab.txt", "a = 1;\n");
    press(&mut session, 'i');
    press_code(&mut session, KeyCode::Tab);
    assert_eq!(session.buffer().to_string(), "    a = 1;\n");

    // A language declares a column count, never a tab character, so a session
    // that keeps hard tabs inserts one tab in every language.
    let directory = TempDir::new("session-hard-tab");
    let path = directory.write("tab.nix", "a = 1;\n");
    let mut settings = EditorSettings::default();
    settings.indent.expand_tab = false;
    let mut hard = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    );
    hard.open_path(path);
    run_file_request(&mut hard);
    press(&mut hard, 'i');
    press_code(&mut hard, KeyCode::Tab);
    assert_eq!(hard.buffer().to_string(), "\ta = 1;\n");
}

#[test]
fn one_shift_step_takes_the_width_of_the_language_or_of_the_settings() {
    // The width of one level is also the step of `>` and `<`, as it is in Vim.
    let (_directory, mut session) = opened("shift.nix", "a = 1;\n");
    type_keys(&mut session, "V>");
    assert_eq!(session.buffer().to_string(), "  a = 1;\n");
    type_keys(&mut session, "<");
    assert_eq!(session.buffer().to_string(), "a = 1;\n");

    // A buffer that no adapter serves keeps the settings width.
    let (_directory, mut session) = opened("shift.txt", "a = 1;\n");
    type_keys(&mut session, "V>");
    assert_eq!(session.buffer().to_string(), "    a = 1;\n");
}

#[test]
fn a_delete_of_every_line_keeps_the_other_window_inside_the_text() {
    let mut session = with_text(&["one", "two", "three", "four", "five"]);
    type_keys(&mut session, "G");
    press_ctrl_code(&mut session, KeyCode::Enter);

    type_keys(&mut session, "ggdG");

    let _ = draw(&session);
    assert_eq!(unfocused_views(&session), [(0, 0, 0)]);
}

#[test]
fn the_cursor_of_another_window_moves_with_its_line() {
    let mut session = split_session_with_lines(40);
    // The other window stands on line 26, column 3, behind the focused one.
    type_keys(&mut session, "26Glll");
    press_ctrl(&mut session, 'h');
    press_ctrl(&mut session, 'k');
    type_keys(&mut session, "gg");
    let before = unfocused_views(&session);
    let (line, column, first) = before[0];
    assert_eq!((line, column), (25, 3));

    type_keys(&mut session, "5Gdd");
    let _ = draw(&session);
    assert_eq!(
        unfocused_views(&session),
        [(24, 3, first.saturating_sub(1))]
    );

    press(&mut session, 'u');
    assert_eq!(unfocused_views(&session), before);
}

#[test]
fn a_save_inside_an_insert_session_keeps_one_undo_step() {
    let (directory, mut session, a, _) = two_files("insert-save");
    type_keys(&mut session, "iA");
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    run_file_request(&mut session);
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(read(&directory, "a.txt"), "Aalpha\n");

    type_keys(&mut session, "B");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(text_of(&session, a), "ABalpha\n");
    press(&mut session, 'u');
    assert_eq!(text_of(&session, a), "alpha\n");
    assert!(
        session.active_buffer().is_modified(),
        "the file holds the saved text"
    );
}

#[test]
fn a_buffer_switch_or_a_click_removes_the_unused_indent() {
    let (_directory, mut session, a, b) = two_files("indent-switch");
    type_keys(&mut session, "i    x");
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, 'o');
    let _ = session.switch_to(b);
    assert_eq!(text_of(&session, a), "    xalpha\n\n");

    let _ = session.switch_to(a);
    type_keys(&mut session, "ggo");
    assert_eq!(text_of(&session, a), "    xalpha\n    \n\n");
    let window = session.windows.focused_window();
    let area = session
        .windows
        .layout()
        .area(window)
        .expect("the window is visible");
    let gutter = gutter_cells(session.buffer(), &session.env.settings.display, area.width);
    let _ = session.handle_event(
        click(
            area.x.saturating_add(gutter),
            area.y.saturating_add(WINBAR_ROWS),
        ),
        NOW,
    );
    assert_eq!(session.mode(), Mode::Insert);
    assert_eq!(text_of(&session, a), "    xalpha\n\n\n");
}
