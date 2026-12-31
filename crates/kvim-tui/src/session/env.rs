//! What the host gave the session: its identity, its access, its geometry, its
//! settings, and its workspace root.
//!
//! A unit reads these through `&Env` and never changes them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::layout::Rect;

use kvim_path::WorktreeRoot;
use kvim_settings::EditorSettings;

use crate::embed::{EditorAccess, EditorInstanceId, EditorPresentation};
use crate::theme::Theme;

/// The facts that the host gave the session.
pub(super) struct Env {
    /// The identity that every published event of this editor carries.
    pub(super) instance: EditorInstanceId,
    /// What the host granted this editor.
    pub(super) access: EditorAccess,
    /// The area that the host gave the editor.
    pub(super) area: Rect,
    /// The fixed presentation that the host realized.
    pub(super) presentation: EditorPresentation,
    /// Every adjustable behavior of the editor.
    pub(super) settings: EditorSettings,
    /// The colors of the editor.
    pub(super) theme: Theme,
    /// The workspace root that every file operation stays inside.
    pub(super) root: Arc<WorktreeRoot>,
    /// The value of one environment variable, for a typed path.
    pub(super) variables: fn(&str) -> Option<OsString>,
    /// The home directory, for a `~` in a typed path.
    pub(super) home_directory: Option<PathBuf>,
}

impl Env {
    /// Returns a path as a message shows it, with the home directory as `~`
    /// (D-007).
    pub(super) fn shown_path(&self, path: &Path) -> String {
        if let Some(home) = self.home_directory.as_deref()
            && let Ok(rest) = path.strip_prefix(home)
        {
            if rest.as_os_str().is_empty() {
                return "~".to_owned();
            }
            return format!("~/{}", rest.display());
        }
        path.display().to_string()
    }
}
