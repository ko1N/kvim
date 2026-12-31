//! The edge detection of the focused buffer.

use kvim_workspace::BufferId;

/// The buffer that the session last followed to the focused window.
///
/// The focused window owns the active buffer, and `Session::active` derives it
/// from there. This value is only the previous one: `follow_focused_window`
/// compares it with the focused buffer to find the edge where a focus change
/// needs its side effects. Nothing else reads it.
#[derive(Clone, Copy, Debug)]
pub(super) struct FocusFollow {
    pub(super) followed: BufferId,
}

impl FocusFollow {
    /// Starts at the buffer that the first window shows.
    pub(super) const fn new(followed: BufferId) -> Self {
        Self { followed }
    }
}
