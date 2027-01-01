//! Tests for the line-engine state of one buffer, built without a session.

use kvim_core::{BufferGeneration, BufferVersion};

use super::*;

fn revision(version: u64) -> BufferRevision {
    BufferRevision::new(
        BufferGeneration::from_number(1),
        BufferVersion::from_number(version),
    )
}

#[test]
fn a_change_of_unknown_lines_or_of_other_states_drops_every_state() {
    let mut lines = BufferLines::default();
    lines.edited(revision(1), revision(2), Some(3));
    assert_eq!(lines.states_revision, Some(revision(2)));
    assert_eq!(lines.kept_states(), 0);
    lines.edited(revision(2), revision(3), None);
    assert_eq!(lines.states_revision, Some(revision(3)));
    assert!(lines.spans().is_empty());
}
