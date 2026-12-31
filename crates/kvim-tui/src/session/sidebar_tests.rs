//! Tests of the file-tree unit. They build the unit, the sinks, and the host
//! facts, never a complete session.

use kvim_input::{Command, TreePrompt};
use kvim_workspace::BufferId;
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::test_unit::{env, message_of, sinks};

/// Builds the window tree of an editor with one buffer.
fn windows(env: &Env) -> Windows {
    Windows::new(BufferId::new(1), env.area, env.settings.windows)
}

/// Builds the unit over one empty workspace directory.
fn unit(directory: &TempDir) -> (SidebarState, Env) {
    let env = env(&directory.path);
    (SidebarState::new(Arc::clone(&env.root)), env)
}

/// Applies one command to a unit and returns the step, or `None` when the unit
/// does not own the command.
fn command(
    state: &mut SidebarState,
    env: &Env,
    out: &mut Sinks,
    command: Command,
) -> Option<Step<TreeEffect>> {
    let windows = windows(env);
    let mut cx = SidebarCx {
        env,
        windows: &windows,
        out,
    };
    state.command(command, None, &mut cx)
}

#[test]
fn a_command_that_starts_a_prompt_returns_the_prompt_effect() {
    let directory = TempDir::new("sidebar-unit-prompt");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();
    for (key, prompt) in [
        (Command::TreeSearch, TreePrompt::Search),
        (Command::TreeAddFile, TreePrompt::AddFile),
        (Command::TreeAddDirectory, TreePrompt::AddDirectory),
        (Command::TreeRename, TreePrompt::Rename),
    ] {
        let step = command(&mut state, &env, &mut out, key).expect("the tree owns the command");
        assert_eq!(step.redraw, Redraw::Skipped);
        let effects: Vec<TreeEffect> = step.effects.drain().collect();
        assert!(
            matches!(effects.as_slice(), [TreeEffect::Prompt(opened)] if *opened == prompt),
            "{key:?}: {effects:?}"
        );
    }
}

#[test]
fn the_search_keys_return_the_match_effect_of_their_direction() {
    let directory = TempDir::new("sidebar-unit-match");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();
    for (key, direction) in [
        (Command::SearchNext, SearchDirection::Forward),
        (Command::SearchPrevious, SearchDirection::Backward),
    ] {
        let step = command(&mut state, &env, &mut out, key).expect("the tree owns the command");
        let effects: Vec<TreeEffect> = step.effects.drain().collect();
        assert!(
            matches!(effects.as_slice(), [TreeEffect::SelectMatch(found)] if *found == direction),
            "{key:?}: {effects:?}"
        );
    }
}

#[test]
fn the_save_key_and_the_window_keys_leave_for_the_coordinator() {
    let directory = TempDir::new("sidebar-unit-leave");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();

    let step = command(&mut state, &env, &mut out, Command::SaveBuffer).expect("owned");
    assert!(matches!(
        step.effects.drain().collect::<Vec<_>>().as_slice(),
        [TreeEffect::SaveActive]
    ));
    for key in [
        Command::CloseWindow,
        Command::FocusWindowLeft,
        Command::ResizeWindowUp,
    ] {
        let step = command(&mut state, &env, &mut out, key).expect("owned");
        assert!(
            matches!(
                step.effects.drain().collect::<Vec<_>>().as_slice(),
                [TreeEffect::Window(sent)] if *sent == key
            ),
            "{key:?}"
        );
    }
}

#[test]
fn a_move_changes_only_the_tree_and_asks_nothing() {
    let directory = TempDir::new("sidebar-unit-move");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();

    let step = command(&mut state, &env, &mut out, Command::MoveDown).expect("owned");

    assert_eq!(step.redraw, Redraw::Needed);
    assert!(step.effects.is_empty());
    assert!(message_of(&out).is_none());
}

#[test]
fn a_command_that_the_tree_does_not_own_falls_through() {
    let directory = TempDir::new("sidebar-unit-foreign");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();

    assert!(command(&mut state, &env, &mut out, Command::PasteAfter).is_none());
    assert!(!tree_owns(Command::PasteAfter));
    assert!(tree_owns(Command::TreeDelete));
}

#[test]
fn a_delete_without_a_selection_reports_the_refusal_and_asks_nothing() {
    let directory = TempDir::new("sidebar-unit-delete");
    let (mut state, env) = unit(&directory);
    let mut out = sinks();

    let step = command(&mut state, &env, &mut out, Command::TreeDelete).expect("owned");

    assert_eq!(step.redraw, Redraw::Needed);
    assert!(
        step.effects.is_empty(),
        "no question opens without an entry"
    );
    let message = message_of(&out).expect("the refusal reaches the message line");
    assert_eq!(message.level(), MessageLevel::Warning);
}

#[test]
fn a_prompt_line_that_names_no_file_returns_the_refusal_to_report() {
    let directory = TempDir::new("sidebar-unit-add");
    let (mut state, _env) = unit(&directory);

    let step = state.prompt(TreePrompt::AddFile, "");

    let effects: Vec<TreeEffect> = step.effects.drain().collect();
    assert!(
        matches!(
            effects.as_slice(),
            [TreeEffect::Mutate(Err(TreeRefusal::EmptyName))]
        ),
        "{effects:?}"
    );
}

#[test]
fn a_search_prompt_starts_the_search_without_an_effect() {
    let directory = TempDir::new("sidebar-unit-search");
    let (mut state, _env) = unit(&directory);

    let step = state.prompt(TreePrompt::Search, "main");

    assert_eq!(step.redraw, Redraw::Needed);
    assert!(step.effects.is_empty());
}

#[test]
fn a_reveal_without_a_file_name_names_the_reason() {
    let directory = TempDir::new("sidebar-unit-reveal");
    let (mut state, env) = unit(&directory);
    let mut windows = windows(&env);
    let mut out = sinks();

    state.reveal(None, &mut windows, &env, &mut out);

    let message = message_of(&out).expect("the reveal reports");
    assert_eq!(message.text(), NO_REVEAL_PATH_NOTE);
}

#[test]
fn a_missing_git_command_reaches_the_message_line_once() {
    let directory = TempDir::new("sidebar-unit-git");
    let (mut state, _env) = unit(&directory);
    let mut out = sinks();

    let first = state.apply_git(Err(GitStatusFailure::CommandMissing), &mut out);
    let second = state.apply_git(Err(GitStatusFailure::CommandMissing), &mut out);

    assert_eq!(first, Redraw::Needed);
    assert_eq!(second, Redraw::Skipped);
    assert_eq!(
        message_of(&out).map(|message| message.text()),
        Some(GIT_MISSING_NOTE)
    );
}

#[test]
fn a_missing_watcher_is_reported_once_and_shares_its_flag_with_a_partial_watch() {
    let directory = TempDir::new("sidebar-unit-watch");
    let (mut state, _env) = unit(&directory);
    let mut out = sinks();

    assert_eq!(state.report_watch_unavailable(&mut out), Redraw::Needed);
    assert_eq!(state.report_watch_unavailable(&mut out), Redraw::Skipped);
    let partial = WatchCoverage {
        refused: 2,
        ..WatchCoverage::default()
    };
    assert_eq!(
        state.report_watch_coverage(partial, &mut out),
        Redraw::Skipped,
        "one session shows one watch report"
    );
}
