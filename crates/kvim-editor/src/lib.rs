//! Modal editing state: cursors, motions, selections, operators, registers, and repeat.
//!
//! The crate is deterministic and pure. It reads no clock, no filesystem, and
//! no terminal. It depends on `core` and `settings` only, and it consumes the
//! semantic commands that `kvim-input` names. Every text change leaves the crate as
//! one [`EditTransaction`](kvim_core::EditTransaction).
//!
//! [`EditingState`] owns the mode and the description that `.` replays. It holds
//! no pending operator: the input owner passes one with its target to
//! [`EditingState::apply_operator`]. [`WindowState`] owns the cursor, the selection
//! anchor, and the viewport, because one window owns its view into a buffer. The
//! system clipboard stays outside the crate: the caller passes the register
//! value in and out. See `docs/text-model.md`, `docs/input-actions.md`,
//! `docs/windows.md`, and `docs/clipboard.md`.
//!
//! Each function that reads buffer text returns a
//! [`TextRead`](kvim_core::TextRead). A command that reaches text that is not
//! resident returns [`NotResident`](kvim_core::NotResident). It can already
//! have changed the state, the window, the registers, or the buffer by then, so
//! the caller runs a command on copies and drops them on that result. The same
//! command then runs on a worker over text that reads every line. See
//! `docs/large-files.md`.
//!
//! # Examples
//!
//! ```
//! use std::num::NonZeroU16;
//!
//! use kvim_core::TextBuffer;
//! use kvim_editor::{
//!     CommandOutcome, EditContext, EditingState, RegisterShape, Registers, Viewport, WindowState,
//! };
//! use kvim_input::Command;
//! use kvim_settings::{EditorSettings, FileSettings};
//!
//! let mut buffer = TextBuffer::from_text("fn main() {\n    let value = 1;\n}\n", kvim_core::BufferBytesMax::default())
//!     .expect("the text is small");
//! let settings = EditorSettings::default();
//! let mut registers = Registers::default();
//! let mut context = EditContext {
//!     buffer: &mut buffer,
//!     settings: &settings,
//!     search: None,
//!     language_indent_width: None,
//!     registers: &mut registers,
//! };
//!
//! let rows = NonZeroU16::new(24).expect("the literal 24 is not zero");
//! let cells = NonZeroU16::new(80).expect("the literal 80 is not zero");
//! let mut window = WindowState::new(Viewport::new(rows, cells));
//! let mut state = EditingState::new();
//!
//! // `yy` yanks the current line, and `p` pastes it below.
//! state.apply(&mut context, &mut window, Command::YankLine, None).unwrap();
//! assert_eq!(
//!     context.registers.unnamed().map(|value| value.shape()),
//!     Some(RegisterShape::Linewise),
//! );
//!
//! let outcome = state.apply(&mut context, &mut window, Command::PasteAfter, None).unwrap();
//! let outcome = outcome.outcome();
//! assert_eq!(outcome, CommandOutcome::Changed);
//! assert_eq!(context.buffer.to_string(), "fn main() {\nfn main() {\n    let value = 1;\n}\n");
//! ```
#![cfg_attr(test, allow(clippy::absolute_paths))]

mod cursor;
mod edit;
mod grapheme;
mod motion;
mod operator;
mod register;
mod search;
mod selection;
mod span;
mod state;
mod text_object;
mod viewport;
mod window;

#[cfg(test)]
mod tests;

pub use cursor::{ColumnLimit, Cursor, PreferredColumn};
pub use edit::{AutoIndent, MoveDirection, selection_move_indent_line};
pub use kvim_input::{Operator, PendingOperator};
pub use motion::{CharClass, matching_bracket};
pub use operator::{MotionKind, motion_kind};
pub use register::{
    NAMED_REGISTERS_MAX, REGISTER_BYTES_MAX, RegisterShape, RegisterValue, RegisterValueError,
    Registers,
};
pub use search::{SearchDirection, SearchError, SearchQuery};
pub use selection::{AnchorPoint, ModeState, Selection};
pub use state::{
    CommandContext, CommandOutcome, CommandResult, EditContext, EditingState, MOTION_COUNT_MAX,
};
pub use text_object::{
    Delimiter, DelimiterShape, TextObject, TextObjectKind, TextObjectScope, WordKind,
};
pub use viewport::{Viewport, ViewportAlignment};
pub use window::WindowState;
