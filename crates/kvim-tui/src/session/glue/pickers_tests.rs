//! Tests for the pickers of the session and for the workspace walk of the path completion.

use std::path::PathBuf;

use kvim_input::{CommandLineCommand, PromptKind};
use kvim_terminal::KeyCode;
use kvim_workspace::{PickerKind, PickerResult};

use crate::completion::CompletionOutcome;
use crate::picker::PickerState;
use crate::session::test_root;

use super::*;
use crate::session::test_support::*;

#[test]
fn both_picker_close_keys_clear_the_picker_and_its_prompt() {
    // The picker reads its keys through the prompt, so `Esc` and `<C-c>` must
    // close both surfaces together. See `add_picker_bindings` in `kvim-input`.
    let open_picker = || {
        let mut session = session(80, 12);
        session.picker.open = Some(PickerState::open(
            PickerKind::Buffers,
            test_root(workspace_root()),
            Vec::new(),
        ));
        let _ = session.open_prompt(PromptKind::Picker);
        session.reconcile_picker();
        assert!(
            session.picker.open.is_some(),
            "the fixture opens the picker"
        );
        assert!(
            session.prompt.line.is_some(),
            "the fixture opens the prompt"
        );
        session
    };

    let mut escaped = open_picker();
    assert_eq!(press_code(&mut escaped, KeyCode::Esc), Redraw::Needed);
    assert!(escaped.picker.open.is_none(), "`Esc` closes the picker");
    assert!(
        escaped.prompt.line.is_none(),
        "`Esc` closes the picker prompt"
    );

    let mut cancelled = open_picker();
    assert_eq!(press_ctrl(&mut cancelled, 'c'), Redraw::Needed);
    assert!(cancelled.picker.open.is_none(), "`<C-c>` closes the picker");
    assert!(
        cancelled.prompt.line.is_none(),
        "`<C-c>` closes the picker prompt"
    );
}

#[test]
fn the_command_line_completes_a_path_with_the_ranking_of_the_picker() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/m");
    answer_completion_walk(&mut session, walked_files());

    // The query reaches the directory of a file, so the completion matches the
    // complete path as the picker does. The two names hold the same score and
    // the same width, so the source order decides between them.
    assert_eq!(
        crate::completion::tests::command_line_candidates("e src/m", &walked_files(), None),
        ["e src/main.rs", "e src/mode.rs"],
        "the completion applies the shared fuzzy ranking"
    );

    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(completion_outcome(&session), CompletionOutcome::Listed);
    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/mode.rs");

    // The completed line keeps the command name that the user typed, and the
    // parser accepts it.
    assert_eq!(
        CommandLineCommand::parse(&prompt_text(&session)),
        Ok(CommandLineCommand::Edit(PathBuf::from("src/mode.rs")))
    );

    // The candidates stay anchored to the typed text, so the cycle wraps.
    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "e src/m");
}

#[test]
fn a_completion_places_the_cursor_after_the_written_candidate() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/m");
    answer_completion_walk(&mut session, walked_files());

    // The candidate replaces the whole line, so the reader continues after it.
    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");
    assert_eq!(prompt_cursor(&session), 13);

    // The cancelled completion restores the typed text, and the cursor follows
    // that text to its end.
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(prompt_text(&session), "e src/m");
    assert_eq!(prompt_cursor(&session), 7);
}

#[test]
fn the_command_line_offers_no_path_before_the_walk_answers() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");

    // The walk still waits for the worker service, so the key changes nothing
    // and reports nothing. The event loop never waits for the result.
    assert_eq!(
        press_completion(&mut session, KeyCode::Tab),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "e src/ma");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");

    // The same key offers the files after the result arrives.
    answer_completion_walk(&mut session, walked_files());
    assert_eq!(press_completion(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e src/main.rs");
}

#[test]
fn a_path_without_a_match_and_an_empty_walk_open_no_list() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e zz");
    answer_completion_walk(&mut session, walked_files());
    assert_eq!(
        press_completion(&mut session, KeyCode::Tab),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "e zz");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");
    press_code(&mut session, KeyCode::Esc);

    // A walk that collected no file leaves the command line in the same state.
    press(&mut session, ':');
    type_keys(&mut session, "e src");
    answer_completion_walk(&mut session, Vec::new());
    assert_eq!(
        press_completion(&mut session, KeyCode::Tab),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "e src");
    assert!(!completing(&session));
    assert_eq!(message(&session), "");
}

#[test]
fn only_the_path_argument_of_edit_reads_the_workspace_files() {
    let mut session = session(60, 12);
    press(&mut session, ':');

    // A line without a blank still names a command, so the name source answers
    // and no walk of the workspace starts.
    type_keys(&mut session, "e");
    assert!(session.take_completion_request().is_none());
    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "edit");
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);

    // `:e!` reloads the buffer, and `:q` closes it, so neither takes a path.
    for line in ["e! src", "q src"] {
        press(&mut session, ':');
        type_keys(&mut session, line);
        assert!(
            session.take_completion_request().is_none(),
            "`:{line}` takes no path, so it asks for no walk"
        );
        assert_eq!(
            press_completion(&mut session, KeyCode::Tab),
            Redraw::Skipped
        );
        assert_eq!(prompt_text(&session), line);
        assert!(!completing(&session));
        press_code(&mut session, KeyCode::Esc);
    }
}

#[test]
fn only_a_line_that_holds_a_path_argument_asks_for_the_workspace_walk() {
    // Most command lines take no path, so they walk no directory at all.
    for line in [
        "w", "q", "wq", "q!", "42", "e", "e!", "q src", "e! src", "x foo",
    ] {
        let mut session = session(60, 12);
        press(&mut session, ':');
        assert_eq!(
            walks_asked(&mut session, line),
            0,
            "`:{line}` holds no path argument, so it asks for no walk"
        );
    }

    // The line asks once, when it first holds a path argument. Every later
    // character of that line asks for no second walk.
    for line in ["e ", "e src/ma", "edit src/main.rs", "e  x"] {
        let mut session = session(60, 12);
        press(&mut session, ':');
        assert_eq!(
            walks_asked(&mut session, line),
            1,
            "`:{line}` holds a path argument, so it asks for exactly one walk"
        );
    }
}

#[test]
fn one_open_command_line_asks_for_one_walk_and_the_next_line_asks_again() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert!(
        session.take_completion_request().is_some(),
        "the path argument asks for one walk"
    );
    // The event loop already took the request, so the rest of the line asks for
    // nothing more.
    type_keys(&mut session, "in");
    assert!(session.take_completion_request().is_none());

    // The walk that the line asked for still answers it.
    apply_completion_walk(&mut session, walked_files());
    press_completion(&mut session, KeyCode::Tab);
    assert_eq!(prompt_text(&session), "e src/main.rs");

    // The closed line drops its files, so the next line asks for its own walk.
    press_code(&mut session, KeyCode::Esc);
    press_code(&mut session, KeyCode::Esc);
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert_eq!(
        press_completion(&mut session, KeyCode::Tab),
        Redraw::Skipped
    );
    assert!(session.take_completion_request().is_some());
}

#[test]
fn a_walk_that_answers_a_closed_command_line_fills_no_list() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e ");
    assert!(
        session.take_completion_request().is_some(),
        "the path argument of the open command line asks for one walk"
    );
    press_code(&mut session, KeyCode::Esc);

    // The line that asked for the walk is gone, so its result fills no cache.
    assert_eq!(
        session.apply_completion_result(PickerResult::Candidates {
            query: String::new(),
            candidates: walked_files().into(),
            coverage: kvim_ui::CandidateCoverage::Complete,
            oversized_ignore_files: Vec::new(),
        }),
        Redraw::Skipped
    );

    // The next command line asks for its own walk and offers no path until it
    // answers.
    press(&mut session, ':');
    type_keys(&mut session, "e src/ma");
    assert!(session.take_completion_request().is_some());
    assert_eq!(
        press_completion(&mut session, KeyCode::Tab),
        Redraw::Skipped
    );
    assert_eq!(prompt_text(&session), "e src/ma");
}

#[test]
fn the_rank_of_an_older_key_or_line_changes_nothing() {
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e src/m");
    answer_completion_walk(&mut session, walked_files());

    // The key queues a rank, and the line keeps its state until it answers.
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src/m");
    let Some(crate::session::CompletionWork::Rank(older)) = session.take_completion_request()
    else {
        panic!("the key asks the worker for a rank");
    };
    let older = crate::session::CompletionWork::Rank(older).run(&Default::default());

    // A newer key replaces the older rank, so the older answer is obsolete.
    assert_eq!(press_code(&mut session, KeyCode::Tab), Redraw::Skipped);
    assert_eq!(session.apply_completion_work(older), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src/m");

    // A rank of a line that the user changed since is obsolete too.
    let newer = session
        .take_completion_request()
        .expect("the newer key queued a rank")
        .run(&Default::default());
    press(&mut session, 'o');
    assert_eq!(session.apply_completion_work(newer), Redraw::Skipped);
    assert_eq!(prompt_text(&session), "e src/mo");
    assert!(!completing(&session));

    // The newest key of the current line completes it.
    assert_eq!(press_completion(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e src/mode.rs");
}

#[test]
fn the_completion_ranks_a_walk_of_many_files_on_the_worker() {
    // More files than the old walk bound of 4096 held.
    const FILES: usize = 20_000;
    let root = test_root(workspace_root());
    let files = (0..FILES)
        .map(|index| {
            let relative = format!("d{}/file{index}.rs", index % 100);
            Candidate::file(
                &root,
                kvim_path::WorktreeRelativePath::new(relative).expect("the fixture path is valid"),
            )
        })
        .collect();
    let mut session = session(60, 12);
    press(&mut session, ':');
    type_keys(&mut session, "e file19999");
    answer_completion_walk(&mut session, files);

    assert_eq!(press_completion(&mut session, KeyCode::Tab), Redraw::Needed);
    assert_eq!(prompt_text(&session), "e d99/file19999.rs");
}
