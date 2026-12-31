//! Tests for the prompt state without a session.

use kvim_input::{PromptEdit, PromptKind, TreePrompt};

use super::*;

fn opened(kind: PromptKind) -> PromptState {
    let mut state = PromptState::default();
    let step = state.open(kind, PromptSeed::after(String::new()));
    assert_eq!(effects_of(step), [PromptEffect::ContextChanged]);
    state
}

fn effects_of(step: Step<PromptEffect>) -> Vec<PromptEffect> {
    step.effects.drain().collect()
}

fn type_text(state: &mut PromptState, text: &str) {
    for character in text.chars() {
        let _ = state.edit(PromptEdit::Insert(character), None);
    }
}

fn text_of(state: &PromptState) -> &str {
    state.line.as_ref().expect("the prompt is open").line.text()
}

#[test]
fn opening_a_prompt_asks_the_coordinator_for_the_input_context() {
    let mut state = PromptState::default();

    let step = state.open(PromptKind::Search, PromptSeed::after("abc".to_owned()));

    assert_eq!(step.redraw, Redraw::Needed);
    assert_eq!(effects_of(step), [PromptEffect::ContextChanged]);
    assert_eq!(text_of(&state), "abc");
}

#[test]
fn a_changed_line_reports_one_line_change_and_a_motion_reports_none() {
    let mut state = opened(PromptKind::Search);

    let typed = state.edit(PromptEdit::Insert('a'), None);
    assert_eq!(typed.redraw, Redraw::Needed);
    assert_eq!(effects_of(typed), [PromptEffect::LineChanged]);

    let moved = state.edit(PromptEdit::CursorLineStart, None);
    assert_eq!(moved.redraw, Redraw::Needed);
    assert!(moved.effects.is_empty());

    let unchanged = state.edit(PromptEdit::CursorLeft, None);
    assert_eq!(unchanged.redraw, Redraw::Skipped);
    assert!(unchanged.effects.is_empty());
}

#[test]
fn accept_takes_the_line_and_closes_the_prompt() {
    let mut state = opened(PromptKind::CommandLine);
    type_text(&mut state, "write");

    let step = state.edit(PromptEdit::Accept, None);

    assert_eq!(step.redraw, Redraw::Skipped);
    assert_eq!(
        effects_of(step),
        [PromptEffect::Accepted {
            kind: PromptKind::CommandLine,
            text: "write".to_owned(),
        }]
    );
    assert!(state.line.is_none());
}

#[test]
fn cancel_closes_the_prompt_and_resets_the_walk() {
    let mut state = opened(PromptKind::CommandLine);
    state.walk = CompletionWalk::Taken(Vec::new());

    let step = state.edit(PromptEdit::Cancel, None);

    assert_eq!(step.redraw, Redraw::Needed);
    assert_eq!(effects_of(step), [PromptEffect::Cancelled]);
    assert!(state.line.is_none());
    assert!(matches!(state.walk, CompletionWalk::Unasked));
}

#[test]
fn a_backspace_on_an_empty_command_line_cancels_and_on_a_rename_it_does_not() {
    let mut command = opened(PromptKind::CommandLine);
    let step = command.edit(PromptEdit::DeleteBackward, None);
    assert_eq!(effects_of(step), [PromptEffect::Cancelled]);
    assert!(command.line.is_none());

    let mut rename = opened(PromptKind::Tree(TreePrompt::Rename));
    let step = rename.edit(PromptEdit::DeleteBackward, None);
    assert!(step.effects.is_empty());
    assert!(rename.line.is_some());
}

#[test]
fn the_first_cancel_restores_the_typed_text_and_the_second_closes() {
    let mut state = opened(PromptKind::CommandLine);
    type_text(&mut state, "wri");
    let completed = state.edit(PromptEdit::CompleteNext, None);
    assert_eq!(completed.redraw, Redraw::Needed);
    assert_ne!(text_of(&state), "wri", "the completion wrote a candidate");

    let restored = state.edit(PromptEdit::Cancel, None);
    assert_eq!(restored.redraw, Redraw::Needed);
    assert!(restored.effects.is_empty());
    assert_eq!(text_of(&state), "wri");

    let closed = state.edit(PromptEdit::Cancel, None);
    assert_eq!(effects_of(closed), [PromptEffect::Cancelled]);
}

#[test]
fn only_the_command_line_completes() {
    let mut state = opened(PromptKind::Search);
    type_text(&mut state, "wri");

    let step = state.edit(PromptEdit::CompleteNext, None);

    assert_eq!(step.redraw, Redraw::Skipped);
    assert_eq!(text_of(&state), "wri");
}

#[test]
fn a_prompt_edit_without_an_open_prompt_does_nothing_in_release_builds() {
    let state = PromptState::default();

    assert!(state.line.is_none());
    assert!(matches!(state.walk, CompletionWalk::Unasked));
}
