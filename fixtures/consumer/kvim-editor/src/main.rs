use std::num::NonZeroU16;

use kvim_core::TextBuffer;
use kvim_editor::{
    CommandOutcome, EditContext, EditingState, Operator, PendingOperator, Registers, Viewport,
    WindowState,
};
use kvim_input::Command;
use kvim_settings::EditorSettings;

fn main() {
    let mut buffer = TextBuffer::from_text("alpha beta\n");
    let settings = EditorSettings::default();
    let mut registers = Registers::default();
    let mut context = EditContext {
        buffer: &mut buffer,
        settings: &settings,
        search: None,
        language_indent_width: None,
        registers: &mut registers,
    };
    let rows = NonZeroU16::new(4).expect("four is nonzero");
    let cells = NonZeroU16::new(40).expect("forty is nonzero");
    let mut window = WindowState::new(Viewport::new(rows, cells));
    let mut editing = EditingState::new();

    let delete = PendingOperator {
        operator: Operator::Delete,
        count: None,
    };
    let changed = editing.apply_operator(
        &mut context,
        &mut window,
        delete,
        Command::MoveNextWordStart,
        None,
        None,
    );
    let changed = changed.expect("a buffer without pins reads every line");
    assert_eq!(changed.outcome(), CommandOutcome::Changed);
    assert_eq!(context.buffer.to_string(), "beta\n");

    editing
        .apply(&mut context, &mut window, Command::Undo, None)
        .expect("a buffer without pins reads every line");
    assert_eq!(context.buffer.to_string(), "alpha beta\n");
}
