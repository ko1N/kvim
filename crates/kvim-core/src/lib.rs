//! Deterministic text model: rope buffer, validated coordinates, edit transactions, undo and redo,
//! and the line difference and three-way merge of buffer texts.
//!
//! The crate performs no input and no output. A caller reads a file elsewhere
//! and hands the text to [`TextBuffer::from_text`].
//!
//! The crate keeps its parts in private modules and re-exports the public
//! items from this file. `ropey` is the text storage. The rope stays private, so
//! no other crate sees a rope type. See `docs/text-model.md` and the dependency
//! ledger in `docs/architecture.md`.
//!
//! # Examples
//!
//! ```
//! use kvim_core::{
//!     CharRange, EditTransaction, TextBuffer, TextChange,
//! };
//!
//! let mut buffer = TextBuffer::from_text("let x = 1;\n");
//!
//! let cursor = buffer.char_position(8).expect("the position exists");
//! let end = buffer.char_position(9).expect("the position exists");
//! let range = CharRange::new(cursor, end).expect("the range ascends");
//! buffer
//!     .apply(EditTransaction::single(cursor, TextChange::replace(range, "42")))
//!     .expect("the range fits the buffer");
//! assert_eq!(buffer.to_string(), "let x = 42;\n");
//!
//! // One undo reverses one user-visible change and restores the cursor.
//! assert_eq!(buffer.undo(), Some(cursor));
//! assert_eq!(buffer.to_string(), "let x = 1;\n");
//! ```
#![cfg_attr(test, allow(clippy::absolute_paths))]

mod buffer;
mod coordinates;
mod difference;
mod history;
mod history_record;
mod indent;
mod large;
mod memory_pages;
mod merge;
mod page_index;
mod page_lines;
mod paged;
mod paged_change;
mod paged_edit;
mod paged_files;
mod paged_view;
mod piece;
mod piece_tree;
mod read;
mod residency;
mod rope_edit;
mod transaction;

#[cfg(test)]
mod tests;

pub use buffer::{
    BufferGeneration, BufferRevision, BufferVersion, COPIED_TEXT_BYTES_MAX, EditError, LineEnding,
    LineSplice, TextBuffer, TextSplice,
};
pub use coordinates::{
    ByteOffset, CharPosition, CoordinateError, LineIndex, SourceColumn, TerminalColumn,
};
pub use difference::{HunkKind, LineDifference, LineHunk, LineSpan, line_difference};
pub use history::{HistoryMove, HistoryState, UNDO_HISTORY_ENTRIES_MAX, UndoStepId};
pub use history_record::{AppliedStep, RecordedChange, RecordedStep};
pub use indent::{IndentPolicy, LineIndent, ShiftDirection};
pub use memory_pages::MemoryPages;
pub use merge::{MergeConflict, ThreeWayMerge, merge_three_way};
pub use page_index::{FileOffset, PageIndex, PageIndexError, PageNumber, PageSummary, PageTotals};
pub use paged::{PagedEditError, PagedText, PieceSpan};
pub use paged_change::ChangedRange;
pub use piece::PageSource;
pub use residency::{LONG_LINE_CHARS, NotResident, PAGE_BYTES, TextRead, VisibleText};
pub use transaction::{CharRange, EditTransaction, TextChange, TransactionError};
