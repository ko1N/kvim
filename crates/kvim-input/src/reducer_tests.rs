use std::num::NonZeroU32;

use kvim_keymap::{CommandOwner, Dispatch, PasteText, Phase, TextFallback, TypedText};
use kvim_settings::InputSettings;

use super::{PendingOperator, Reduction, SemanticOperation, SemanticReducer};
use crate::{BindingScope, Command, InputContext, Mode, Operator, PromptKind, is_register_name};

fn reducer() -> SemanticReducer {
    SemanticReducer::new(InputSettings::default())
}

fn surface(command: Command) -> Dispatch<Command> {
    Dispatch::Surface { command }
}

fn typed(value: char) -> Dispatch<Command> {
    Dispatch::Text {
        owner: CommandOwner::Surface,
        text: TypedText::Typed(value),
    }
}

/// The reduction of one target that completes a waiting operator.
fn completion(
    command: Command,
    count: Option<u32>,
    operator: Operator,
    operator_count: Option<u32>,
    register: Option<char>,
) -> Reduction {
    Reduction::Operation(SemanticOperation {
        command,
        count: count.and_then(NonZeroU32::new),
        register,
        operator: Some(PendingOperator {
            operator,
            count: operator_count.and_then(NonZeroU32::new),
        }),
    })
}

fn operation(command: Command, count: Option<u32>, register: Option<char>) -> Reduction {
    Reduction::Operation(SemanticOperation {
        command,
        count: count.and_then(NonZeroU32::new),
        register,
        operator: None,
    })
}

#[test]
fn a_count_composes_from_digits_and_clears_after_the_operation() {
    let mut reducer = reducer();
    assert_eq!(
        reducer.reduce(surface(Command::CountDigitThree)).reduction,
        Reduction::Prefix
    );
    assert_eq!(reducer.phases().count, Phase::Pending);
    assert_eq!(
        reducer.reduce(surface(Command::MoveDown)).reduction,
        operation(Command::MoveDown, Some(3), None)
    );
    assert_eq!(reducer.phases().count, Phase::Empty);
}

#[test]
fn the_zero_motion_becomes_the_zero_digit_while_a_count_is_open() {
    let mut reducer = reducer();
    assert_eq!(
        reducer.reduce(surface(Command::MoveFirstColumn)).reduction,
        operation(Command::MoveFirstColumn, None, None),
        "`0` alone is the first-column motion"
    );
    reducer.reduce(surface(Command::CountDigitOne));
    assert_eq!(
        reducer.reduce(surface(Command::MoveFirstColumn)).reduction,
        Reduction::Prefix,
        "`0` after `1` extends the count"
    );
    assert_eq!(
        reducer.reduce(surface(Command::MoveDown)).reduction,
        operation(Command::MoveDown, Some(10), None)
    );
}

#[test]
fn a_count_above_the_maximum_resets_every_phase() {
    let mut reducer = reducer();
    for _ in 0..4 {
        assert_eq!(
            reducer.reduce(surface(Command::CountDigitNine)).reduction,
            Reduction::Prefix
        );
    }
    assert_eq!(
        reducer.reduce(surface(Command::CountDigitNine)).reduction,
        Reduction::Unbound,
        "the count maximum is 9,999, so the fifth digit is invalid input"
    );
    assert_eq!(reducer.phases().count, Phase::Empty);
    assert_eq!(
        reducer.reduce(surface(Command::MoveDown)).reduction,
        operation(Command::MoveDown, None, None)
    );
}

#[test]
fn an_operator_opens_its_scope_and_one_command_closes_it() {
    let mut reducer = reducer();
    assert_eq!(
        reducer.reduce(surface(Command::DeleteOverMotion)).reduction,
        operation(Command::DeleteOverMotion, None, None)
    );
    assert_eq!(reducer.active_scope(), BindingScope::OperatorPending);
    assert_eq!(reducer.phases().operator, Phase::Pending);
    // `d2w` keeps the operator through the count and the motion.
    reducer.reduce(surface(Command::CountDigitTwo));
    assert_eq!(reducer.active_scope(), BindingScope::OperatorPending);
    assert_eq!(
        reducer
            .reduce(surface(Command::MoveNextWordStart))
            .reduction,
        completion(
            Command::MoveNextWordStart,
            Some(2),
            Operator::Delete,
            None,
            None
        )
    );
    assert_eq!(reducer.phases().operator, Phase::Empty);
    assert_eq!(reducer.active_scope(), BindingScope::Mode(Mode::Normal));
}

#[test]
fn a_register_qualifies_exactly_one_operation() {
    let mut reducer = reducer();
    assert_eq!(
        reducer.reduce(surface(Command::SelectRegister)).reduction,
        Reduction::Prefix
    );
    assert_eq!(reducer.active_scope(), BindingScope::RegisterSelection);
    assert_eq!(
        reducer.active_scope().text_fallback(),
        TextFallback::Typed(CommandOwner::Surface)
    );
    assert_eq!(reducer.reduce(typed('a')).reduction, Reduction::Prefix);
    assert_eq!(reducer.phases().register, Phase::Pending);
    assert_eq!(
        reducer.reduce(surface(Command::YankLine)).reduction,
        operation(Command::YankLine, None, Some('a'))
    );
    assert_eq!(reducer.phases().register, Phase::Empty);
    assert_eq!(
        reducer.reduce(surface(Command::YankLine)).reduction,
        operation(Command::YankLine, None, None),
        "the register applies to one operation only"
    );
}

#[test]
fn a_register_selection_takes_a_count_and_a_name_together() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::CountDigitTwo));
    reducer.reduce(surface(Command::SelectRegister));
    reducer.reduce(typed('z'));
    assert_eq!(
        reducer.reduce(surface(Command::DeleteOverMotion)).reduction,
        operation(Command::DeleteOverMotion, Some(2), Some('z'))
    );
}

#[test]
fn register_name_predicate_accepts_only_canonical_names() {
    for name in ['a', 'Z', '0', '9', '"', '_'] {
        assert!(is_register_name(name), "{name:?} must name a register");
    }
    for name in [' ', '!', '界', '\n'] {
        assert!(!is_register_name(name), "{name:?} must not name a register");
    }
}

#[test]
fn an_invalid_register_name_resets_the_selection() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::SelectRegister));
    assert_eq!(reducer.reduce(typed(' ')).reduction, Reduction::Unbound);
    assert_eq!(reducer.phases().register, Phase::Empty);

    let mut pasted = reducer;
    pasted.reduce(surface(Command::SelectRegister));
    let block = PasteText::new("ab").expect("the block is bounded");
    assert_eq!(
        pasted
            .reduce(Dispatch::Text {
                owner: CommandOwner::Surface,
                text: TypedText::Pasted(block),
            })
            .reduction,
        Reduction::Unbound,
        "a paste names no register"
    );
}

#[test]
fn every_reset_path_clears_the_count_the_operator_and_the_register() {
    let open = |reducer: &mut SemanticReducer| {
        reducer.reduce(surface(Command::CountDigitTwo));
        reducer.reduce(surface(Command::SelectRegister));
        reducer.reduce(typed('b'));
        reducer.reduce(surface(Command::DeleteOverMotion));
        reducer.reduce(surface(Command::CountDigitThree));
    };

    let mut cancelled = reducer();
    open(&mut cancelled);
    assert_eq!(cancelled.cancel().reduction, Reduction::Cancelled);
    assert!(cancelled.phases().is_idle());

    let mut unbound = reducer();
    open(&mut unbound);
    assert_eq!(
        unbound.reduce(Dispatch::Unbound).reduction,
        Reduction::Unbound
    );
    assert!(unbound.phases().is_idle());

    // The declaring scope reports the same input as a cancellation, and the
    // reducer answers it with the same reset and the same reduction.
    let mut cancelled_scope = reducer();
    open(&mut cancelled_scope);
    assert_eq!(
        cancelled_scope.reduce(Dispatch::Cancelled).reduction,
        Reduction::Unbound
    );
    assert!(cancelled_scope.phases().is_idle());

    let mut unsupported = reducer();
    open(&mut unsupported);
    assert_eq!(
        unsupported.reduce(Dispatch::Unsupported).reduction,
        Reduction::Unsupported
    );
    assert!(unsupported.phases().is_idle());

    let mut changed = reducer();
    open(&mut changed);
    changed.set_context(InputContext::Mode(Mode::Visual));
    assert!(changed.phases().is_idle());

    let mut prompted = reducer();
    open(&mut prompted);
    prompted.set_context(InputContext::NORMAL.open_prompt(PromptKind::Search));
    let phases = prompted.phases();
    assert!(!phases.count.is_pending() && !phases.operator.is_pending());
    assert!(!phases.register.is_pending() && phases.prompt.is_pending());
}

#[test]
fn a_cancel_without_an_operator_reports_a_cancellation() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::CountDigitFive));
    assert_eq!(reducer.cancel().reduction, Reduction::Cancelled);
}

#[test]
fn every_state_change_publishes_a_new_generation() {
    let mut reducer = reducer();
    let start = reducer.snapshot().generation;
    let counted = reducer.reduce(surface(Command::CountDigitFour)).context;
    assert_ne!(counted.generation, start);
    let moved = reducer.reduce(surface(Command::MoveDown)).context;
    assert_ne!(moved.generation, counted.generation);

    // A typed character changes no phase, so it keeps the generation and
    // the pending prefix of the shared resolver.
    reducer.set_context(InputContext::Mode(Mode::Insert));
    let before = reducer.snapshot().generation;
    let published = reducer.reduce(typed('a')).context;
    assert_eq!(published.generation, before);
    assert_eq!(
        published.text_fallback,
        TextFallback::Typed(CommandOwner::Surface)
    );
}

#[test]
fn a_pending_sequence_publishes_the_text_object_phase_in_its_own_scopes() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::DeleteOverMotion));
    let armed = reducer.reduce(Dispatch::Pending);
    assert_eq!(armed.reduction, Reduction::Prefix);
    assert_eq!(armed.context.phases.text_object, Phase::Pending);
    assert_eq!(
        armed.context.generation,
        reducer.snapshot().generation,
        "a pending prefix publishes no new generation"
    );
    assert_eq!(
        reducer
            .reduce(surface(Command::SelectInnerWord))
            .context
            .phases
            .text_object,
        Phase::Empty
    );

    let mut normal = reducer;
    normal.set_context(InputContext::NORMAL);
    assert_eq!(
        normal.reduce(Dispatch::Pending).context.phases.text_object,
        Phase::Empty,
        "Normal mode binds no text object, so `g` opens no object phase"
    );
}

#[test]
fn a_prompt_context_publishes_its_scope_and_its_text_fallback() {
    let mut reducer = reducer();
    reducer.set_context(InputContext::NORMAL.open_prompt(PromptKind::CommandLine));
    let snapshot = reducer.snapshot();
    assert_eq!(snapshot.scope, BindingScope::Prompt);
    assert_eq!(
        snapshot.text_fallback,
        TextFallback::Typed(CommandOwner::Surface)
    );
    assert!(snapshot.phases.prompt.is_pending());

    reducer.set_context(InputContext::NORMAL.open_confirmation());
    assert_eq!(reducer.snapshot().scope, BindingScope::Confirmation);
}

#[test]
fn a_picker_prompt_puts_the_picker_table_above_the_query() {
    let mut reducer = reducer();
    reducer.set_context(InputContext::Picker.open_prompt(PromptKind::Picker));
    let context = reducer.dispatch_context();
    assert_eq!(context.overlay, Some(BindingScope::Picker));
    assert_eq!(context.global, None);
    assert_eq!(context.focus.scope, BindingScope::Prompt);
}

/// Builds the outcome of one key that a preceding scope took from a pending
/// sequence of this surface.
fn interrupted(command: Command) -> Dispatch<Command> {
    Dispatch::Interrupted {
        owner: CommandOwner::Host,
        command,
    }
}

#[test]
fn an_interruption_drops_the_count_of_the_cancelled_sequence() {
    let mut reducer = reducer();
    assert_eq!(
        reducer.reduce(surface(Command::CountDigitThree)).reduction,
        Reduction::Prefix
    );
    assert_eq!(reducer.phases().count, Phase::Pending);

    let reduced = reducer.reduce(interrupted(Command::OpenFilePicker));
    assert_eq!(
        reduced.reduction,
        operation(Command::OpenFilePicker, None, None),
        "the count belongs to the cancelled sequence, so it qualifies no command"
    );
    assert_eq!(reducer.phases().count, Phase::Empty);
    assert!(reduced.context.phases.is_idle());
}

#[test]
fn an_interruption_disarms_a_waiting_operator() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::DeleteOverMotion));
    assert_eq!(reducer.active_scope(), BindingScope::OperatorPending);

    assert_eq!(
        reducer
            .reduce(interrupted(Command::OpenFilePicker))
            .reduction,
        operation(Command::OpenFilePicker, None, None)
    );
    assert_eq!(reducer.phases().operator, Phase::Empty);
    assert_eq!(
        reducer.active_scope(),
        BindingScope::Mode(Mode::Normal),
        "the cancelled operator no longer owns the keys"
    );

    assert_eq!(
        reducer
            .reduce(surface(Command::MoveNextWordStart))
            .reduction,
        operation(Command::MoveNextWordStart, None, None),
        "the next motion is a plain motion, not the target of the cancelled operator"
    );
}

#[test]
fn an_interruption_drops_a_selected_register() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::SelectRegister));
    assert_eq!(reducer.reduce(typed('a')).reduction, Reduction::Prefix);
    assert_eq!(reducer.phases().register, Phase::Pending);

    assert_eq!(
        reducer
            .reduce(interrupted(Command::OpenFilePicker))
            .reduction,
        operation(Command::OpenFilePicker, None, None),
        "the register belongs to the cancelled sequence"
    );
    assert_eq!(reducer.phases().register, Phase::Empty);
}

#[test]
fn the_completion_carries_the_operator_with_its_count_and_register() {
    let mut reducer = reducer();
    reducer.reduce(surface(Command::SelectRegister));
    reducer.reduce(typed('a'));
    reducer.reduce(surface(Command::CountDigitTwo));
    reducer.reduce(surface(Command::DeleteOverMotion));
    reducer.reduce(surface(Command::CountDigitThree));
    assert_eq!(
        reducer
            .reduce(surface(Command::MoveNextWordStart))
            .reduction,
        completion(
            Command::MoveNextWordStart,
            Some(3),
            Operator::Delete,
            Some(2),
            Some('a')
        )
    );
}

#[test]
fn a_host_command_reaches_a_waiting_operator_once() {
    let mut reducer = reducer();
    reducer.apply(Command::ChangeOverMotion, None, Some('a'));
    assert_eq!(
        reducer
            .apply(Command::MoveNextWordEnd, None, None)
            .reduction,
        completion(
            Command::MoveNextWordEnd,
            None,
            Operator::Change,
            None,
            Some('a')
        )
    );
    assert_eq!(
        reducer
            .apply(Command::MoveNextWordEnd, None, None)
            .reduction,
        operation(Command::MoveNextWordEnd, None, None)
    );
}

#[test]
fn an_unbound_key_and_an_overflowing_count_drop_the_operator() {
    let digits: &[Command] = &[Command::CountDigitNine; 5];
    for dropping in [&[][..], digits] {
        let mut reducer = reducer();
        reducer.reduce(surface(Command::DeleteOverMotion));
        for digit in dropping {
            reducer.reduce(surface(*digit));
        }
        if dropping.is_empty() {
            reducer.reduce(Dispatch::Unbound);
        }
        assert_eq!(
            reducer.reduce(surface(Command::MoveDown)).reduction,
            operation(Command::MoveDown, None, None)
        );
    }
}

#[test]
fn a_command_that_is_no_target_drops_the_operator_and_runs_alone() {
    let mut reducer = reducer();
    reducer.apply(Command::DeleteOverMotion, None, Some('a'));
    assert_eq!(
        reducer.apply(Command::SaveBuffer, None, None).reduction,
        operation(Command::SaveBuffer, None, None)
    );
    assert_eq!(
        reducer.apply(Command::MoveDown, None, None).reduction,
        operation(Command::MoveDown, None, None)
    );
}
