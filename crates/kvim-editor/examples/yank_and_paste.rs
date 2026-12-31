//! Applies the modal commands `yy` and `p` to one buffer and reads the result.
//!
//! The crate is deterministic: it reads no clock, no file, and no terminal. A
//! caller owns the buffer, the registers, and the window, passes them in one
//! [`EditContext`], and applies one semantic command at a time.
//!
//! Run it with `cargo run -p kvim-editor --example yank_and_paste`.

use std::error::Error;
use std::num::NonZeroU16;

use kvim_core::{BufferBytesMax, TextBuffer};
use kvim_editor::{
    CommandOutcome, EditContext, EditingState, RegisterShape, Registers, Viewport, WindowState,
};
use kvim_input::Command;
use kvim_settings::EditorSettings;

fn main() -> Result<(), Box<dyn Error>> {
    let mut buffer = TextBuffer::from_text(
        "fn main() {\n    let value = 1;\n}\n",
        BufferBytesMax::default(),
    )?;
    let settings = EditorSettings::default();
    let mut registers = Registers::default();
    let mut context = EditContext {
        buffer: &mut buffer,
        settings: &settings,
        search: None,
        language_indent_width: None,
        registers: &mut registers,
    };
    let rows = NonZeroU16::new(24).expect("24 is not zero");
    let cells = NonZeroU16::new(80).expect("80 is not zero");
    let mut window = WindowState::new(Viewport::new(rows, cells));
    let mut state = EditingState::new();

    // `yy` yanks the current line into the unnamed register.
    state
        .apply(&mut context, &mut window, Command::YankLine, None)
        .unwrap();
    assert_eq!(
        context.registers.unnamed().map(|value| value.shape()),
        Some(RegisterShape::Linewise)
    );

    // `p` pastes that line below the cursor as one edit transaction.
    let outcome = state
        .apply(&mut context, &mut window, Command::PasteAfter, None)
        .unwrap()
        .outcome();
    assert_eq!(outcome, CommandOutcome::Changed);
    println!("{}", context.buffer);
    Ok(())
}
