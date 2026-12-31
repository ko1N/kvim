//! The fixtures of the unit tests.
//!
//! A unit test builds only the unit, a [`Sinks`], and an [`Env`]. This file
//! does not name the session, so a unit test never builds a complete one.

use std::path::Path;
use std::sync::Arc;

use ratatui::layout::Rect;

use kvim_path::WorktreeRoot;
use kvim_settings::EditorSettings;

use super::command_line::no_variable;
use super::env::Env;
use super::messages::Message;
use super::out::Sinks;
use crate::embed::{EditorAccess, EditorInstanceId, EditorPresentation};
use crate::theme::Theme;

/// Creates the sinks of an editor that reported nothing.
pub(super) fn sinks() -> Sinks {
    Sinks::new(EditorInstanceId::allocate(), false)
}

/// Creates the facts of an editor over one workspace directory.
pub(super) fn env(directory: &Path) -> Env {
    Env {
        instance: EditorInstanceId::allocate(),
        access: EditorAccess::ReadWrite,
        area: Rect::new(0, 0, 80, 24),
        presentation: EditorPresentation::default(),
        settings: EditorSettings::default(),
        theme: Theme::new(),
        root: Arc::new(WorktreeRoot::open(directory).expect("the test workspace root exists")),
        variables: no_variable,
        home_directory: None,
    }
}

/// Returns the message that the message line shows.
pub(super) fn message_of(sinks: &Sinks) -> Option<&Message> {
    sinks.messages.message.as_ref()
}
