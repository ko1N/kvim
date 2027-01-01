//! Tests for the language requests of the session.

use kvim_language::LspError;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;

use crate::language::LanguageRequestKind;

use super::*;
use crate::session::test_support::*;

#[test]
fn an_unsupported_target_is_rejected_and_leaves_the_editor_usable() {
    let directory = TempDir::new("session-reject");
    let mut session = file_session(&directory.path);

    // The target is a directory below the root, because the root itself names
    // no worktree-relative path and the transition rejects it before the read.
    session.open_path(directory.dir("nested"));
    run_file_request(&mut session);
    assert_eq!(
        session.message().map(|message| message.level()),
        Some(MessageLevel::Error)
    );
    assert_eq!(session.buffers().len(), 1, "no buffer holds a directory");

    press(&mut session, 'i');
    type_keys(&mut session, "text");
    assert_eq!(session.buffer().to_string(), "text\n");
}

#[test]
fn a_server_that_the_workspace_does_not_use_is_reported_once_and_editing_continues() {
    let directory = TempDir::new("session-unused-server");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    // The load queues one open. This workspace uses no declared server of the
    // buffer, which is a normal state and not a failure.
    refuse_language_requests_with(&mut session, || LspError::UnusedInWorkspace);
    assert_eq!(
        message(&session),
        "this workspace uses no language server for this buffer; editing continues",
        "an unused server names its own state, not a missing installation"
    );

    // The state reaches the message line once, so a later question repeats it
    // never.
    type_keys(&mut session, " k");
    refuse_language_requests_with(&mut session, || LspError::UnusedInWorkspace);
    assert_eq!(message(&session), "");

    // The editor stays fully usable without the server.
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");
}

#[test]
fn a_missing_language_server_is_reported_once_and_editing_continues() {
    let directory = TempDir::new("session-missing-server");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    // The load queues one open, which reaches no server on this system.
    refuse_language_requests(&mut session);
    assert_eq!(
        message(&session),
        "no language server serves this buffer",
        "a missing server is a normal state, not a failure"
    );

    // Every later question finds the state already reported. `Space e` reads
    // the published diagnostics instead, so it asks no server at all.
    for keys in [" k", "gd"] {
        type_keys(&mut session, keys);
        refuse_language_requests(&mut session);
        assert_eq!(
            message(&session),
            "",
            "`{keys}` must not repeat the report of a missing server"
        );
    }

    // The editor stays fully usable without a language server.
    press(&mut session, 'i');
    type_keys(&mut session, "// ");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "// fn main() {}\n");
}

#[test]
fn a_refusal_opens_no_document_again_without_a_lost_copy() {
    let directory = TempDir::new("session-refused-request");
    let path = directory.write("main.rs", "fn main() {}\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    refuse_language_requests(&mut session);

    // The edit queues one incremental change of the document.
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    let change = session
        .take_language_request()
        .expect("the edit queued one synchronization");
    assert_eq!(change.kind(), LanguageRequestKind::Synchronization);

    // No running session took the change, so no copy of that document exists
    // and no fresh open can repair one.
    let _ = session.apply_language_dispatch(&change, Err(LspError::NoServerDeclared));
    assert!(
        session.take_language_request().is_none(),
        "a refusal that names no running session opens no document again"
    );

    // A question carries no text, so its refusal leaves no copy behind. The
    // editor releases the question and opens no document again.
    type_keys(&mut session, "gd");
    let query = session
        .take_language_request()
        .expect("the keys asked one question");
    assert_eq!(query.kind(), LanguageRequestKind::Query);
    let _ = session.apply_language_dispatch(&query, Err(LspError::NoServerDeclared));
    assert!(
        session.take_language_request().is_none(),
        "a refused question opens no document again"
    );

    // The editor stays fully usable after both refusals.
    press(&mut session, 'i');
    type_keys(&mut session, "y");
    press_code(&mut session, KeyCode::Esc);
    assert_eq!(session.buffer().to_string(), "yxfn main() {}\n");
}

#[test]
fn the_format_on_save_toggle_changes_the_active_buffer_alone() {
    let directory = TempDir::new("session-format-toggle");
    let first = directory.write("first.rs", "one\n");
    let second = directory.write("second.rs", "two\n");
    let mut session = file_session(&directory.path);

    session.open_path(first.clone());
    run_file_request(&mut session);
    session.open_path(second);
    run_file_request(&mut session);

    assert_eq!(
        session.status().formatter,
        crate::session::EditorFormatterStatus::AvailableEnabled
    );

    // Every new buffer follows the settings default, so its save formats first.
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "format-on-save asks the language server before the write"
    );
    run_file_request(&mut session);

    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is off for this buffer");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        !asks_a_question(&mut session),
        "the toggled buffer saves its content as it is"
    );
    run_file_request(&mut session);

    // The toggle is per buffer, so no other buffer and no default changed. The
    // first file is loaded already, so its path reaches its buffer without a
    // new read.
    session.open_path(first);
    assert!(session.take_file_request().is_none());
    assert_eq!(session.active_buffer().name(), "first.rs");
    session.handle_event(TerminalEvent::Key(Key::ctrl(KeyCode::Char('s'))), NOW);
    assert!(
        asks_a_question(&mut session),
        "the toggle of one buffer never changes another buffer"
    );
    run_file_request(&mut session);

    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is off for this buffer");
    type_keys(&mut session, " cf");
    assert_eq!(message(&session), "format-on-save is on for this buffer");
}

#[test]
fn a_transaction_of_many_changes_sends_the_complete_text_in_one_replacement() {
    let directory = TempDir::new("session-replace");
    let path = directory.write("main.rs", "a\nb\nc\nd\n");
    let mut session = file_session(&directory.path);

    session.open_path(path);
    run_file_request(&mut session);
    refuse_language_requests(&mut session);

    // A block delete over four lines is one transaction of four changes, and
    // the changes cost more than the eight bytes of the text.
    press_ctrl(&mut session, 'v');
    type_keys(&mut session, "jjjd");
    let request = session
        .take_language_request()
        .expect("the edit queued one synchronization");
    let crate::language::LanguageRequest::Replace { text, .. } = request else {
        panic!("many changes become one replacement, not {request:?}");
    };
    // A worker builds the text from the snapshot of the request.
    let text = text.build().expect("a rope snapshot builds");
    assert_eq!(&*text, session.buffer().to_string().as_str());
    assert_eq!(&*text, "\n\n\n\n", "the replacement carries the new text");
    assert!(
        session.take_language_request().is_none(),
        "the document stays open and no fresh open follows"
    );
}
