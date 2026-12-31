//! The relations between limits that no single crate can state.
//!
//! Each limit has its own anchor in its doc comment. A relation joins two
//! limits of two crates, and the crates cannot import each other, so this test
//! reads both and fails when one moves alone (D-022). See
//! `plans/001-limit-decisions.md`.

#![cfg(feature = "worktree")]

use kvim_core::{BUFFER_BYTES_MAX, COPIED_TEXT_BYTES_MAX};
use kvim_editor::REGISTER_BYTES_MAX;
use kvim_embed::{FILE_SIDEBAR_DEPTH_MAX, FILE_SIDEBAR_ROOT_LABEL_BYTES_MAX};
use kvim_keymap::SEQUENCE_KEYS_MAX;
use kvim_language::FORMATTER_OUTPUT_BYTES_MAX;
use kvim_lsp::{LSP_DOCUMENT_BYTES_MAX, LSP_MESSAGE_BYTES_MAX};
use kvim_path::{WORKTREE_PATH_BYTES_MAX, WORKTREE_PATH_COMPONENTS_MAX};
use kvim_runtime::{RuntimeLimits, WATCH_BLOCKING_THREADS, parallelism};
use kvim_settings::{FILE_BYTES_MAX, PENDING_KEYS_MAX, RECOVERY_BYTES_MAX};
use kvim_workspace::{IGNORE_FILE_BYTES_MAX, RECOVERY_RECORD_BYTES_MAX, UNDO_FILE_BYTES_MAX};

/// The bytes that one escaped byte of a document takes in a JSON string, at
/// most: `\u00XX`.
const JSON_ESCAPE_BYTES_MAX: usize = 6;

/// The room that the envelope of a document message takes, in bytes.
const MESSAGE_ENVELOPE_BYTES: usize = 64 * 1024;

#[test]
fn one_text_bound_holds_for_every_owner_of_one_text() {
    // The buffer, the file, the recovery text, the ignore file, and the
    // document that a server reads all hold the text of one buffer.
    assert_eq!(FILE_BYTES_MAX, BUFFER_BYTES_MAX);
    assert_eq!(RECOVERY_BYTES_MAX, FILE_BYTES_MAX);
    assert_eq!(IGNORE_FILE_BYTES_MAX, FILE_BYTES_MAX);
    assert_eq!(LSP_DOCUMENT_BYTES_MAX as u64, FILE_BYTES_MAX);
    // A copy holds a buffer and the two line endings that a CRLF rewrite adds.
    assert_eq!(COPIED_TEXT_BYTES_MAX as u64, BUFFER_BYTES_MAX + 2);
    assert_eq!(REGISTER_BYTES_MAX, COPIED_TEXT_BYTES_MAX);
    // A formatter writes the text of one buffer to each stream, and an undo
    // file keeps the text of one buffer and its changes.
    assert!(FORMATTER_OUTPUT_BYTES_MAX as u64 >= FILE_BYTES_MAX);
    const {
        assert!(UNDO_FILE_BYTES_MAX >= FILE_BYTES_MAX);
    }
}

#[test]
fn a_recovery_record_holds_the_largest_text_and_the_longest_path() {
    let path = WORKTREE_PATH_BYTES_MAX as u64;
    assert!(RECOVERY_RECORD_BYTES_MAX >= RECOVERY_BYTES_MAX + path);
}

#[test]
fn the_path_depth_follows_from_the_path_bytes() {
    // Each component takes one byte and one separator at least.
    const {
        assert!(WORKTREE_PATH_COMPONENTS_MAX * 2 <= WORKTREE_PATH_BYTES_MAX);
    }
    assert_eq!(
        usize::from(FILE_SIDEBAR_DEPTH_MAX),
        WORKTREE_PATH_COMPONENTS_MAX
    );
    const {
        assert!(FILE_SIDEBAR_ROOT_LABEL_BYTES_MAX >= WORKTREE_PATH_BYTES_MAX);
    }
}

#[test]
fn the_pending_keys_equal_the_longest_key_sequence() {
    assert_eq!(PENDING_KEYS_MAX, SEQUENCE_KEYS_MAX);
}

#[test]
fn one_message_holds_one_document_with_every_byte_escaped() {
    let largest = JSON_ESCAPE_BYTES_MAX * LSP_DOCUMENT_BYTES_MAX + MESSAGE_ENVELOPE_BYTES;
    assert!(LSP_MESSAGE_BYTES_MAX >= largest);
}

#[test]
fn the_blocking_threads_cover_every_worker_permit() {
    // The hosts add the worker permits of each runtime and one thread for each
    // watcher, and state the sum as the blocking threads of the executor.
    assert!(parallelism() >= 1);
    const {
        assert!(WATCH_BLOCKING_THREADS >= 1);
    }
    for workers in [1, 2, 8, 64] {
        let limits = RuntimeLimits::new(workers, 1).expect("the limits are nonzero");
        assert!(limits.blocking_threads() >= limits.workers());
    }
    let default = RuntimeLimits::default();
    assert_eq!(default.workers(), parallelism());
    assert_eq!(default.processes(), parallelism());
    assert!(default.blocking_threads() >= default.workers());
}
