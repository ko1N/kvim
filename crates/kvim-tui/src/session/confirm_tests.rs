//! Tests of the confirmation unit, built without a session.

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use kvim_ui::DialogStyles;

use super::*;

fn open(confirmations: &mut Confirmations) {
    assert_eq!(
        confirmations.open_question("Delete one entry", ConfirmedAction::Report),
        ConfirmationRequest::Opened
    );
}

fn shown(confirmations: &Confirmations) {
    let area = Rect::new(0, 0, 40, 10);
    let mut target = CellBuffer::empty(area);
    confirmations
        .open
        .as_ref()
        .expect("a question is open")
        .confirmation()
        .face
        .render(
            &mut target,
            area,
            area,
            DialogStyles::default(),
            Style::default(),
        );
}

fn effects(step: Step<ConfirmEffect>) -> Vec<ConfirmEffect> {
    step.effects.drain().collect()
}

#[test]
fn a_second_question_is_refused_and_changes_nothing() {
    let mut confirmations = Confirmations::default();
    open(&mut confirmations);
    assert_eq!(
        confirmations.open_question("Another", ConfirmedAction::Report),
        ConfirmationRequest::Refused
    );
    assert_eq!(
        confirmations.open.as_ref().expect("open").question(),
        "Delete one entry"
    );
}

#[test]
fn yes_closes_the_question_and_performs_after_the_context_change() {
    let mut confirmations = Confirmations::default();
    open(&mut confirmations);
    shown(&confirmations);
    let step = confirmations.key(DialogKey::Char('y'));
    assert_eq!(step.redraw, Redraw::Needed);
    assert!(confirmations.open.is_none());
    let list = effects(step);
    assert!(matches!(
        list.as_slice(),
        [
            ConfirmEffect::ContextChanged,
            ConfirmEffect::Perform(ConfirmedAction::Report)
        ]
    ));
}

#[test]
fn no_and_escape_decline() {
    for key in [DialogKey::Char('n'), DialogKey::Esc] {
        let mut confirmations = Confirmations::default();
        open(&mut confirmations);
        shown(&confirmations);
        let list = effects(confirmations.key(key));
        assert!(matches!(
            list.as_slice(),
            [
                ConfirmEffect::ContextChanged,
                ConfirmEffect::Declined(ConfirmedAction::Report)
            ]
        ));
    }
}

#[test]
fn a_key_before_the_first_frame_answers_nothing() {
    let mut confirmations = Confirmations::default();
    open(&mut confirmations);
    assert!(confirmations.question_awaits_frame());
    let step = confirmations.key(DialogKey::Char('y'));
    assert_eq!(step.redraw, Redraw::Skipped);
    assert!(step.effects.is_empty());
    assert!(confirmations.open.is_some());
}

#[test]
fn only_a_result_question_asks_about_a_result() {
    let mut confirmations = Confirmations::default();
    assert!(!confirmations.asks_about_result());
    open(&mut confirmations);
    assert!(!confirmations.asks_about_result());
}
