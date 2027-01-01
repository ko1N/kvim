//! The `impl Session` part of each unit.
//!
//! A unit lives in `session/<unit>.rs` and owns its state and its behavior.
//! The glue of a unit lives in `session/glue/<unit>.rs`: the host entry points
//! of the unit, the delegates that other files call, and the applier of its
//! effects (D-039). The unit files of the later steps move their `impl Session`
//! blocks here.
mod analysis;
mod change_list;
mod change_restore;
mod changes;
mod clipboard_ops;
mod commit_marks;
mod completion_walk;
mod confirm;
mod file_ops;
mod follow;
mod held_input;
mod host_command;
mod host_text;
mod language_wait;
mod large_change;
mod large_file;
mod large_restore;
mod large_save;
mod open;
mod pickers;
mod pointer;
mod prompt;
mod recovery;
mod reload;
mod residency;
mod save;
mod search;
mod sidebar;
mod source_report;
mod source_view;
mod tree_change;
mod waiting;
mod whole_text;
