//! The private which-key overlay of one session.

use kvim_input::WhichKeyRow;

/// The state of the private which-key overlay.
///
/// A session that leaves the overlay to its host never shows rows, so the
/// state names that case apart from a session that shows none right now.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) enum WhichKey {
    /// The host paints the overlay, so this session never derives rows.
    Disabled,
    /// The session derives rows, and none show now.
    #[default]
    Hidden,
    /// The rows that show now.
    Showing(Vec<WhichKeyRow>),
}

impl WhichKey {
    /// Starts hidden, or disabled when the host paints the overlay.
    pub(super) const fn new(embedded: bool) -> Self {
        if embedded {
            Self::Hidden
        } else {
            Self::Disabled
        }
    }

    /// Reports whether this session derives and paints the overlay.
    pub(super) const fn is_embedded(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Reports whether rows show now.
    pub(super) const fn is_showing(&self) -> bool {
        matches!(self, Self::Showing(_))
    }

    /// Returns the rows that show now.
    pub(super) fn rows(&self) -> Option<&[WhichKeyRow]> {
        match self {
            Self::Showing(rows) => Some(rows),
            Self::Disabled | Self::Hidden => None,
        }
    }

    /// Selects whether this session derives the overlay. A host overlay
    /// removes the rows.
    pub(super) fn set_embedded(&mut self, embedded: bool) {
        match (embedded, &*self) {
            (false, _) => *self = Self::Disabled,
            (true, Self::Disabled) => *self = Self::Hidden,
            (true, _) => {}
        }
    }

    /// Replaces the rows and reports whether the overlay changed.
    pub(super) fn show(&mut self, rows: Option<Vec<WhichKeyRow>>) -> bool {
        debug_assert!(
            rows.is_none() || self.is_embedded(),
            "a disabled overlay never derives rows"
        );
        let next = match rows {
            Some(rows) => Self::Showing(rows),
            None if self.is_embedded() => Self::Hidden,
            None => Self::Disabled,
        };
        if *self == next {
            return false;
        }
        *self = next;
        true
    }
}

#[cfg(test)]
#[path = "which_key_tests.rs"]
mod tests;
