//! Behavior tests for the language-server client over a deterministic mock
//! server.
//!
//! The mock server speaks the framing layer, so the tests cover the real
//! protocol path. No test starts a language server of the host system.

use std::num::NonZeroU8;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time;

use kvim_core::{BufferVersion, CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_lsp::{
    ContentChange, DocumentPosition, LSP_STDERR_LINE_BYTES_MAX, LspError, ServerReport, SourceSpan,
};
use kvim_settings::EditorSettings;

use crate::MarkupBody;
use crate::editor::document::{DiagnosticSet, MarkupKind, ReportState, content_changes};
use crate::editor::markup::MarkupDocument;
use crate::editor::progress::{ProgressPercentage, ProgressReport, ProgressStage};
use crate::editor::session::{
    LSP_DIAGNOSTIC_PULL_DELAY, LanguageOutcome, LanguageRequestId, MarkupText, hover_contents,
};
use crate::mock::{
    self, DOCUMENT, DOCUMENT_URI, FULL_SYNC, Harness, INCREMENTAL_SYNC, MockServer, ROOT,
    TEST_DEADLINE, connected, connected_to_any_file, pipe, queued_session, session,
};
use crate::{
    CommentStyle, CompletionPolicy, DiagnosticSeverity, Grammar, IndentRule, IndentScope,
    LanguageAdapter, LanguageCatalogEntry, LanguageRegistry, LanguageServerDeclaration,
    LanguageServerId, LanguageServiceProfile, LanguageServices, NeverCancelled, RustAdapter,
    ServerFormatting, ServerLoad, SessionGeneration, SyntaxHighlighter,
};

/// The node kind that a test adapter indents.
const TEST_INDENT_SCOPES: [IndentScope; 1] = [IndentScope::whole("block")];

/// The number of columns that one indent level takes in a test adapter.
///
/// The value matches the four-column default of the settings, so no test
/// measures a language convention of its own.
const TEST_INDENT_WIDTH: NonZeroU8 = NonZeroU8::new(4).expect("the literal 4 is not zero");

/// Returns a buffer with the exact test document content.
fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, kvim_core::BufferBytesMax::default())
        .expect("the test text is small")
}

/// Opens the test document and returns its buffer.
async fn opened(harness: &Harness, server: &mut MockServer, text: &str) -> TextBuffer {
    let buffer = buffer(text);
    harness
        .handle()
        .open(Path::new(DOCUMENT), buffer.version(), Arc::from(text))
        .expect("the queue is empty");
    let notification = server.expect("textDocument/didOpen").await;
    assert_eq!(notification["params"]["textDocument"]["uri"], DOCUMENT_URI);
    assert_eq!(notification["params"]["textDocument"]["text"], text);
    buffer
}

/// Edits the test document and synchronizes the new buffer version.
async fn edited(
    harness: &Harness,
    server: &mut MockServer,
    text: &mut TextBuffer,
) -> BufferVersion {
    let cursor = text.char_position(0).expect("the position exists");
    let transaction = EditTransaction::single(cursor, TextChange::insert(cursor, "// note\n"));
    let before = text.clone();
    let changes = content_changes(&before, &transaction)
        .unwrap()
        .expect("one change stays in bounds");
    let version = text
        .apply(transaction)
        .expect("the position fits the buffer");
    harness
        .handle()
        .change(Path::new(DOCUMENT), version, changes)
        .expect("the queue is empty");
    server.expect("textDocument/didChange").await;
    version
}

#[tokio::test(start_paused = true)]
async fn initializes_and_shuts_down_in_protocol_order() {
    let (mut harness, mut server) = connected();
    server.handshake().await;

    // The session sends `shutdown` and `exit` and waits for no answer, then it
    // ends the process group (D-023).
    harness.stop();
    server.expect("shutdown").await;
    server.expect("exit").await;

    assert!(matches!(harness.next().await, LanguageOutcome::Stopped));
    harness.task.await.expect("the session task ends cleanly");
}

#[tokio::test(start_paused = true)]
async fn rejects_a_server_that_confirms_an_unknown_position_encoding() {
    let (mut harness, mut server) = connected();
    let initialize = server.expect("initialize").await;
    server
        .respond(
            &initialize["id"],
            json!({ "capabilities": { "positionEncoding": "utf-32" } }),
        )
        .await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed {
            error: LspError::UnsupportedEncoding,
            ..
        }
    ));
}

/// The test document of every position-encoding test.
///
/// The first line holds one character above the Basic Multilingual Plane, so
/// its byte columns and its UTF-16 columns differ after that character.
const WIDE_DOCUMENT: &str = "let a = \"\u{1f600}\";\nlet b = 1;\n";

/// The byte column of the closing quotation mark of [`WIDE_DOCUMENT`].
const QUOTE_BYTE_COLUMN: u32 = 13;

/// The UTF-16 column of that same quotation mark.
const QUOTE_UTF16_COLUMN: u32 = 11;

/// The byte column and the UTF-16 column of the character before it agree.
const EMOJI_COLUMN: u32 = 9;

/// Starts one session whose server names no position encoding.
///
/// The protocol defines UTF-16 for that answer, so the session converts every
/// column. See `docs/language-services.md`.
async fn utf16_session() -> (Harness, MockServer) {
    let (harness, mut server) = connected();
    server.handshake_with(None).await;
    (harness, server)
}

#[tokio::test(start_paused = true)]
async fn a_utf16_session_converts_a_received_diagnostic_range() {
    let (mut harness, mut server) = utf16_session().await;
    let text = opened(&harness, &mut server, WIDE_DOCUMENT).await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": DOCUMENT_URI,
                "diagnostics": [{
                    "range": { "start": { "line": 0, "character": EMOJI_COLUMN },
                               "end": { "line": 0, "character": QUOTE_UTF16_COLUMN } },
                    "message": "wide",
                }],
            }
        }))
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the diagnostics");
    };
    assert!(set.is_current(text.version()));
    assert_eq!(
        set.diagnostics()[0].span,
        SourceSpan::new(
            DocumentPosition::new(0, EMOJI_COLUMN),
            DocumentPosition::new(0, QUOTE_BYTE_COLUMN),
        ),
        "the range marks the wide character in byte columns"
    );
}

#[tokio::test(start_paused = true)]
async fn a_utf16_session_rejects_a_range_that_splits_a_character() {
    let (mut harness, mut server) = utf16_session().await;
    let _text = opened(&harness, &mut server, WIDE_DOCUMENT).await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": DOCUMENT_URI,
                "diagnostics": [{
                    "range": { "start": { "line": 0, "character": EMOJI_COLUMN + 1 },
                               "end": { "line": 0, "character": QUOTE_UTF16_COLUMN } },
                    "message": "inside the surrogate pair",
                }],
            }
        }))
        .await;

    // kvim publishes no partial result, so one rejected position rejects the
    // complete set.
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Refused {
            error: LspError::InvalidPosition,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_utf16_session_sends_a_converted_position_and_change_range() {
    let (mut harness, mut server) = utf16_session().await;
    let mut text = opened(&harness, &mut server, WIDE_DOCUMENT).await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, QUOTE_BYTE_COLUMN),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    assert_eq!(
        sent["params"]["position"],
        json!({ "line": 0, "character": QUOTE_UTF16_COLUMN })
    );
    server.respond(&sent["id"], Value::Null).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Hover { .. }
    ));

    // The insertion sits behind the wide character, so its column differs
    // between the two encodings.
    let cursor = text.char_position(10).expect("the position exists");
    let transaction = EditTransaction::single(cursor, TextChange::insert(cursor, "x"));
    let before = text.clone();
    let changes = content_changes(&before, &transaction)
        .unwrap()
        .expect("one change stays in bounds");
    assert_eq!(changes[0].span.start.byte_column, QUOTE_BYTE_COLUMN);
    let version = text
        .apply(transaction)
        .expect("the position fits the buffer");
    harness
        .handle()
        .change(Path::new(DOCUMENT), version, changes)
        .expect("the queue is empty");
    let sent = server.expect("textDocument/didChange").await;
    assert_eq!(
        sent["params"]["contentChanges"][0]["range"],
        json!({
            "start": { "line": 0, "character": QUOTE_UTF16_COLUMN },
            "end": { "line": 0, "character": QUOTE_UTF16_COLUMN },
        })
    );

    // The mirror now holds the changed text, so the next conversion reads the
    // line that the server holds.
    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            version,
            DocumentPosition::new(0, QUOTE_BYTE_COLUMN + 1),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    assert_eq!(
        sent["params"]["position"],
        json!({ "line": 0, "character": QUOTE_UTF16_COLUMN + 1 })
    );
    server.respond(&sent["id"], Value::Null).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Hover { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_utf16_session_converts_a_definition_and_a_formatting_range() {
    let (mut harness, mut server) = utf16_session().await;
    let text = opened(&harness, &mut server, WIDE_DOCUMENT).await;
    let expected = SourceSpan::new(
        DocumentPosition::new(0, EMOJI_COLUMN),
        DocumentPosition::new(0, QUOTE_BYTE_COLUMN),
    );

    harness
        .handle()
        .definition(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/definition").await;
    server
        .respond(
            &sent["id"],
            json!([{
                "uri": DOCUMENT_URI,
                "range": { "start": { "line": 0, "character": EMOJI_COLUMN },
                           "end": { "line": 0, "character": QUOTE_UTF16_COLUMN } },
            }]),
        )
        .await;
    let LanguageOutcome::Definition { locations, .. } = harness.next().await else {
        panic!("the session answers the definition");
    };
    assert_eq!(locations[0].span, expected);

    harness
        .handle()
        .format(Path::new(DOCUMENT), text.version())
        .expect("the queue is empty");
    let sent = server.expect("textDocument/formatting").await;
    server
        .respond(
            &sent["id"],
            json!([{
                "range": { "start": { "line": 0, "character": EMOJI_COLUMN },
                           "end": { "line": 0, "character": QUOTE_UTF16_COLUMN } },
                "newText": "!",
            }]),
        )
        .await;
    let LanguageOutcome::Formatting { edits, .. } = harness.next().await else {
        panic!("the session answers the formatting");
    };
    assert_eq!(edits.edits()[0].span, expected);
}

#[tokio::test(start_paused = true)]
async fn synchronizes_open_change_and_close() {
    let (harness, mut server) = connected();
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn main() {}\nlet x = 1;\n").await;

    let start = text.char_position(3).expect("the position exists");
    let end = text.char_position(7).expect("the position exists");
    let range = CharRange::new(start, end).expect("the range ascends");
    let transaction = EditTransaction::single(start, TextChange::replace(range, "run"));
    let before = text.clone();
    let changes = content_changes(&before, &transaction)
        .unwrap()
        .expect("one change stays inside the bound");
    let version = text.apply(transaction).expect("the range fits the buffer");

    harness
        .handle()
        .change(Path::new(DOCUMENT), version, changes)
        .expect("the queue is empty");
    let notification = server.expect("textDocument/didChange").await;
    assert_eq!(notification["params"]["textDocument"]["version"], 2);
    let change = &notification["params"]["contentChanges"][0];
    assert_eq!(
        change["range"]["start"],
        json!({ "line": 0, "character": 3 })
    );
    assert_eq!(change["range"]["end"], json!({ "line": 0, "character": 7 }));
    assert_eq!(change["text"], "run");

    harness
        .handle()
        .close(Path::new(DOCUMENT))
        .expect("the queue is empty");
    let notification = server.expect("textDocument/didClose").await;
    assert_eq!(notification["params"]["textDocument"]["uri"], DOCUMENT_URI);
}

/// Applies one transaction to the buffer and synchronizes the new version.
///
/// The call returns the `didChange` notification that the session sent, so the
/// caller reads what the server receives.
async fn synchronized(
    harness: &Harness,
    server: &mut MockServer,
    text: &mut TextBuffer,
    transaction: EditTransaction,
) -> Value {
    let before = text.clone();
    let changes = content_changes(&before, &transaction)
        .unwrap()
        .expect("the changes stay inside the bound");
    let version = text.apply(transaction).expect("the changes fit the buffer");
    harness
        .handle()
        .change(Path::new(DOCUMENT), version, changes)
        .expect("the queue is empty");
    server.expect("textDocument/didChange").await
}

/// Applies one received full change to the copy that the mock server holds.
///
/// A full change carries the complete text of the document and no range, so the
/// copy takes that text. The copy is then the exact text of the server, and the
/// caller compares it with the buffer.
fn applied_full_change(copy: &mut String, notification: &Value) {
    let changes = notification["params"]["contentChanges"]
        .as_array()
        .expect("the notification carries a change list");
    assert_eq!(changes.len(), 1, "one full change replaces the document");
    let change = &changes[0];
    assert!(
        change.get("range").is_none(),
        "a full change carries no range, but the session sent {change}"
    );
    *copy = change["text"]
        .as_str()
        .expect("the change carries the document text")
        .to_owned();
}

/// Returns the transaction that replaces the first `name` with `replacement`.
fn renaming(text: &TextBuffer, name: &str, replacement: &str) -> EditTransaction {
    let source = text.to_string();
    let offset = source.find(name).expect("the buffer holds the name");
    // Every character before the name is one byte, so the byte offset is also
    // the character offset.
    let start = text.char_position(offset).expect("the position exists");
    let end = text
        .char_position(offset + name.len())
        .expect("the position exists");
    let range = CharRange::new(start, end).expect("the range ascends");
    EditTransaction::single(start, TextChange::replace(range, replacement))
}

#[tokio::test(start_paused = true)]
async fn a_full_server_receives_the_complete_text_of_every_change() {
    let (harness, mut server) = connected();
    server
        .handshake_capabilities(json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": FULL_SYNC,
        }))
        .await;
    let mut text = opened(&harness, &mut server, "fn main() {}\nlet x = 1;\n").await;
    // The mock applies every change that it receives, exactly as a server does,
    // so the test compares the text of the server with the text of the buffer.
    let mut copy = text.to_string();

    // One insertion at the start of the document.
    let start = text.char_position(0).expect("the position exists");
    let notification = synchronized(
        &harness,
        &mut server,
        &mut text,
        EditTransaction::single(start, TextChange::insert(start, "// note\n")),
    )
    .await;
    assert_eq!(notification["params"]["textDocument"]["version"], 2);
    applied_full_change(&mut copy, &notification);
    assert_eq!(copy, text.to_string(), "the copy holds the first edit");

    // One replacement inside a line.
    let transaction = renaming(&text, "main", "run");
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;
    assert_eq!(notification["params"]["textDocument"]["version"], 3);
    applied_full_change(&mut copy, &notification);
    assert_eq!(copy, text.to_string(), "the copy holds the replacement");

    // Two changes of one transaction, which the session sends in descending
    // order.
    let first = text.char_position(0).expect("the position exists");
    let second = text.char_position(3).expect("the position exists");
    let transaction = EditTransaction::new(
        first,
        vec![
            TextChange::insert(first, "> "),
            TextChange::insert(second, "< "),
        ],
    )
    .expect("the changes ascend");
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;
    applied_full_change(&mut copy, &notification);
    assert_eq!(copy, text.to_string(), "the copy holds both changes");

    // One insertion of text above the Basic Multilingual Plane, and one further
    // insertion after it, so the copy proves that no offset drifts.
    let start = text.char_position(0).expect("the position exists");
    let transaction = EditTransaction::single(start, TextChange::insert(start, "// \u{1f600}\n"));
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;
    applied_full_change(&mut copy, &notification);
    assert_eq!(copy, text.to_string(), "the copy holds the wide character");

    let transaction = renaming(&text, "let x", "let y");
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;
    assert_eq!(notification["params"]["textDocument"]["version"], 6);
    applied_full_change(&mut copy, &notification);
    assert_eq!(copy, text.to_string(), "the copy holds the last edit");
}

#[tokio::test(start_paused = true)]
async fn the_object_form_of_the_capability_selects_the_full_change() {
    let (harness, mut server) = connected();
    // `marksman` names a full synchronization in this exact shape, so the shape
    // is production traffic. See `docs/language-services.md`.
    server
        .handshake_capabilities(json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": { "openClose": true, "change": FULL_SYNC },
        }))
        .await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    let transaction = renaming(&text, "main", "run");
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;

    assert_eq!(
        notification["params"]["contentChanges"],
        json!([{ "text": "fn run() {}\n" }])
    );
}

#[tokio::test(start_paused = true)]
async fn the_object_form_of_the_capability_selects_the_incremental_change() {
    let (harness, mut server) = connected();
    server
        .handshake_capabilities(json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": { "openClose": true, "change": INCREMENTAL_SYNC },
        }))
        .await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    let transaction = renaming(&text, "main", "run");
    let notification = synchronized(&harness, &mut server, &mut text, transaction).await;

    // The incremental notification carries the range of the change and nothing
    // else, which is the exact shape that every incremental server receives.
    assert_eq!(
        notification["params"]["contentChanges"],
        json!([{
            "range": {
                "start": { "line": 0, "character": 3 },
                "end": { "line": 0, "character": 7 },
            },
            "text": "run",
        }])
    );
}

#[tokio::test(start_paused = true)]
async fn a_replacement_sends_the_complete_text_in_one_change_without_a_range() {
    for (sync, name) in [
        (json!(FULL_SYNC), "full"),
        (
            json!({ "openClose": true, "change": INCREMENTAL_SYNC }),
            "incremental",
        ),
    ] {
        let (harness, mut server) = connected();
        server
            .handshake_capabilities(json!({
                "positionEncoding": "utf-8",
                "textDocumentSync": sync,
            }))
            .await;
        let _ = opened(&harness, &mut server, "fn main() {}\n").await;

        // The replacement keeps the document open, so the server gets no close.
        let mut replaced = buffer("one\ntwo\nthree\n");
        harness
            .handle()
            .replace(
                Path::new(DOCUMENT),
                replaced.version(),
                Arc::from(replaced.to_string()),
            )
            .expect("the queue is empty");
        let notification = server.expect("textDocument/didChange").await;
        assert_eq!(
            notification["params"]["textDocument"]["version"], 2,
            "{name}"
        );
        assert_eq!(
            notification["params"]["contentChanges"],
            json!([{ "text": "one\ntwo\nthree\n" }]),
            "the {name} server reads one change without a range"
        );

        // Later changes convert against the new text.
        let transaction = renaming(&replaced, "two", "2");
        let next = synchronized(&harness, &mut server, &mut replaced, transaction).await;
        assert_eq!(next["params"]["textDocument"]["version"], 3, "{name}");
        if name == "incremental" {
            assert_eq!(
                next["params"]["contentChanges"][0]["range"],
                json!({
                    "start": { "line": 1, "character": 0 },
                    "end": { "line": 1, "character": 3 },
                })
            );
        } else {
            assert_eq!(
                next["params"]["contentChanges"][0]["text"],
                "one\n2\nthree\n"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_asks_for_no_synchronization_receives_no_change() {
    let (harness, mut server) = connected();
    // The result names no `textDocumentSync` capability. The protocol defines
    // that answer as no synchronization, so the session sends no `didChange`.
    server
        .handshake_capabilities(json!({ "positionEncoding": "utf-8" }))
        .await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    let transaction = renaming(&text, "main", "run");
    let before = text.clone();
    let changes = content_changes(&before, &transaction)
        .unwrap()
        .expect("the changes stay inside the bound");
    let version = text.apply(transaction).expect("the changes fit the buffer");
    harness
        .handle()
        .change(Path::new(DOCUMENT), version, changes)
        .expect("the queue is empty");
    harness
        .handle()
        .close(Path::new(DOCUMENT))
        .expect("the queue is empty");

    // The close follows the change, so the next message proves that the change
    // sent nothing.
    let notification = server.expect("textDocument/didClose").await;
    assert_eq!(notification["params"]["textDocument"]["uri"], DOCUMENT_URI);
}

#[tokio::test(start_paused = true)]
async fn derives_descending_changes_from_one_transaction() {
    let text = buffer("ab\ncd\n");
    let first = text.char_position(0).expect("the position exists");
    let second = text.char_position(3).expect("the position exists");
    let transaction = EditTransaction::new(
        first,
        vec![
            TextChange::insert(first, "> "),
            TextChange::insert(second, "> "),
        ],
    )
    .expect("the changes ascend");

    let changes = content_changes(&text, &transaction)
        .unwrap()
        .expect("two changes stay in bounds");

    // The protocol applies the changes in order, so the later change must come
    // first. Otherwise the second range would describe text that the first
    // change already moved.
    assert_eq!(
        changes[0].span,
        SourceSpan::new(DocumentPosition::new(1, 0), DocumentPosition::new(1, 0))
    );
    assert_eq!(
        changes[1].span,
        SourceSpan::new(DocumentPosition::new(0, 0), DocumentPosition::new(0, 0))
    );
}

#[tokio::test(start_paused = true)]
async fn publishes_diagnostics_in_position_order() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": DOCUMENT_URI,
                "version": 1,
                "diagnostics": [
                    { "range": { "start": { "line": 0, "character": 9 },
                                 "end": { "line": 0, "character": 11 } },
                      "severity": 2, "message": "late" },
                    { "range": { "start": { "line": 0, "character": 3 },
                                 "end": { "line": 0, "character": 7 } },
                      "severity": 1, "message": "early", "source": "mock" }
                ]
            }
        }))
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the diagnostics");
    };
    assert_eq!(set.path(), Path::new(DOCUMENT));
    assert!(set.is_current(text.version()));
    let messages: Vec<&str> = set
        .diagnostics()
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(messages, ["early", "late"]);
    assert_eq!(set.diagnostics()[0].severity, DiagnosticSeverity::Error);
    assert_eq!(set.diagnostics()[0].source, "mock");
    assert_eq!(set.diagnostics()[1].severity, DiagnosticSeverity::Warning);
    // The second diagnostic carries no `source` field, so the declaration
    // identifier of its session names the producer.
    assert_eq!(set.diagnostics()[1].source, mock::SERVER.server());
}

#[tokio::test(start_paused = true)]
async fn drops_diagnostics_of_an_obsolete_document_revision() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    // Revision 1 is obsolete once the buffer reaches revision 2.
    let current = edited(&harness, &mut server, &mut text).await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": DOCUMENT_URI, "version": 1, "diagnostics": [] }
        }))
        .await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": DOCUMENT_URI, "version": 2, "diagnostics": [] }
        }))
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the current diagnostics");
    };
    // Only the current revision reaches the editor, so the obsolete set never
    // becomes visible.
    assert!(set.is_current(current));
}

#[tokio::test(start_paused = true)]
async fn answers_a_definition_inside_the_workspace() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    let request = harness
        .handle()
        .definition(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 3),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/definition").await;
    assert_eq!(
        sent["params"]["position"],
        json!({ "line": 0, "character": 3 })
    );
    server
        .respond(
            &sent["id"],
            json!([
                { "uri": DOCUMENT_URI,
                  "range": { "start": { "line": 0, "character": 3 },
                             "end": { "line": 0, "character": 7 } } },
                { "uri": "file:///etc/passwd",
                  "range": { "start": { "line": 0, "character": 0 },
                             "end": { "line": 0, "character": 1 } } }
            ]),
        )
        .await;

    let LanguageOutcome::Definition {
        request: answered,
        revision,
        locations,
    } = harness.next().await
    else {
        panic!("the session answers the definition");
    };
    assert_eq!(answered, request);
    assert_eq!(revision, text.revision());
    // The target outside the workspace root never reaches the editor.
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].path, Path::new(DOCUMENT));
}

#[tokio::test(start_paused = true)]
async fn offers_a_definition_outside_the_workspace_when_asked_to() {
    let (mut harness, mut server) = connected_to_any_file();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    let _request = harness
        .handle()
        .definition(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 3),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/definition").await;
    let range = json!({ "start": { "line": 2, "character": 1 },
                        "end": { "line": 2, "character": 4 } });
    server
        .respond(
            &sent["id"],
            json!([
                { "uri": "file:///usr/lib/dependency.rs", "range": range },
                { "uri": "file:///usr/lib/../secret", "range": range },
                { "uri": "https://example.com/a.rs", "range": range },
            ]),
        )
        .await;

    let LanguageOutcome::Definition { locations, .. } = harness.next().await else {
        panic!("the session answers the definition");
    };
    // A traversal and another scheme stay refused.
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].path, Path::new("/usr/lib/dependency.rs"));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_reaches_outside_serves_a_document_outside_the_root() {
    let (mut harness, mut server) = connected_to_any_file();
    server.handshake().await;
    // The server named this file in a definition answer, so the editor opens
    // it at that server.
    let outside = Path::new("/usr/lib/dependency.rs");
    let text = buffer("pub fn far() {}\n");
    harness
        .handle()
        .open(outside, text.version(), Arc::from(text.to_string()))
        .expect("the queue is empty");
    let opened = server.expect("textDocument/didOpen").await;
    assert_eq!(
        opened["params"]["textDocument"]["uri"],
        "file:///usr/lib/dependency.rs"
    );

    let asked = harness
        .handle()
        .hover(outside, text.version(), DocumentPosition::new(0, 7))
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    assert_eq!(
        sent["params"]["textDocument"]["uri"],
        "file:///usr/lib/dependency.rs"
    );
    server
        .respond(&sent["id"], json!({ "contents": "far" }))
        .await;
    let LanguageOutcome::Hover { request, .. } = harness.next().await else {
        panic!("the session answers the hover");
    };
    assert_eq!(request, asked);

    // Its findings reach the editor too.
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": "file:///usr/lib/dependency.rs",
                "diagnostics": [{
                    "range": { "start": { "line": 0, "character": 7 },
                               "end": { "line": 0, "character": 10 } },
                    "message": "unused",
                }],
            },
        }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the findings of the outside document");
    };
    assert_eq!(set.path(), outside);
}

#[tokio::test(start_paused = true)]
async fn answers_a_hover() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 3),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .respond(
            &sent["id"],
            json!({ "contents": { "kind": "markdown", "value": "fn main()" } }),
        )
        .await;

    let LanguageOutcome::Hover { markup, .. } = harness.next().await else {
        panic!("the session answers the hover");
    };
    let markup = markup.expect("the server described the symbol");
    assert_eq!(markup.text, "fn main()");
    assert_eq!(
        markup.kind,
        MarkupKind::Markdown,
        "the answer names its markup, and the session carries that name"
    );
}

#[tokio::test(start_paused = true)]
async fn applies_formatting_as_one_undoable_transaction() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn  main() {}\n").await;

    harness
        .handle()
        .format(Path::new(DOCUMENT), text.version())
        .expect("the queue is empty");
    let sent = server.expect("textDocument/formatting").await;
    // The mock server serves no adapter, so the request carries the settings
    // width. See `a_formatting_request_carries_the_indent_width_of_its_language`
    // for a language that declares its own width.
    assert_eq!(sent["params"]["options"]["tabSize"], 4);
    assert_eq!(sent["params"]["options"]["insertSpaces"], true);
    server
        .respond(
            &sent["id"],
            json!([{
                "range": { "start": { "line": 0, "character": 2 },
                           "end": { "line": 0, "character": 4 } },
                "newText": " "
            }]),
        )
        .await;

    let LanguageOutcome::Formatting { edits, .. } = harness.next().await else {
        panic!("the session answers the formatting");
    };
    let cursor = text.char_position(0).expect("the position exists");
    let transaction = edits
        .transaction(&text, cursor)
        .unwrap()
        .expect("the version still matches")
        .expect("the formatter changes the buffer");
    text.apply(transaction).expect("the range fits the buffer");
    assert_eq!(text.to_string(), "fn main() {}\n");

    // One undo reverses the complete format.
    text.undo().expect("the transaction is undoable");
    assert_eq!(text.to_string(), "fn  main() {}\n");
}

#[tokio::test(start_paused = true)]
async fn a_formatting_request_carries_the_indent_width_of_its_language() {
    // The session serves a language that indents with two columns, while the
    // settings tab width stays at four.
    let columns = NonZeroU8::new(2).expect("the literal 2 is not zero");
    let (harness, mut server) = mock::connected_with_indent_columns(columns);
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn  main() {}\n").await;

    harness
        .handle()
        .format(Path::new(DOCUMENT), text.version())
        .expect("the queue is empty");
    let sent = server.expect("textDocument/formatting").await;
    assert_eq!(sent["params"]["options"]["tabSize"], 2);
    assert_eq!(
        sent["params"]["options"]["insertSpaces"], true,
        "the language declares the width alone, so the settings keep the tab rule"
    );
}

#[test]
fn formatting_edits_reject_an_obsolete_buffer_version() {
    let mut text = buffer("fn  main() {}\n");
    let version = text.version();
    let edits = crate::FormatEdits::new(
        PathBuf::from(DOCUMENT),
        version,
        vec![crate::TextEdit {
            span: SourceSpan::new(DocumentPosition::new(0, 2), DocumentPosition::new(0, 4)),
            text: " ".to_owned(),
        }],
    );
    let cursor = text.char_position(0).expect("the position exists");
    let insert = TextChange::insert(cursor, "//\n");
    text.apply(EditTransaction::single(cursor, insert))
        .expect("the position fits the buffer");

    let error = edits
        .transaction(&text, cursor)
        .unwrap()
        .expect_err("the buffer changed after the request");
    assert!(matches!(error, LspError::StaleVersion));
}

#[test]
fn a_formatting_range_behind_the_text_ends_at_the_end_of_the_text() {
    // `fish-lsp` names the whole document with the largest position of the
    // protocol as its end.
    let text = buffer("if true\necho a\nend\n");
    let far = DocumentPosition::new(2_147_483_647, 2_147_483_647);
    let edits = crate::FormatEdits::new(
        PathBuf::from(DOCUMENT),
        text.version(),
        vec![crate::TextEdit {
            span: SourceSpan::new(DocumentPosition::new(0, 0), far),
            text: "if true\n    echo a\nend\n".to_owned(),
        }],
    );
    let cursor = text.char_position(0).expect("the position exists");

    let transaction = edits
        .transaction(&text, cursor)
        .unwrap()
        .expect("the range ends at the end of the text")
        .expect("the format changes the text");
    let mut formatted = text.clone();
    formatted.apply(transaction).expect("the edit fits");
    assert_eq!(formatted.to_string(), "if true\n    echo a\nend\n");

    // A start behind the text is an insert at its end, as in Neovim.
    let appended = crate::FormatEdits::new(
        PathBuf::from(DOCUMENT),
        text.version(),
        vec![crate::TextEdit {
            span: SourceSpan::new(far, far),
            text: "# end\n".to_owned(),
        }],
    );
    let transaction = appended
        .transaction(&text, cursor)
        .unwrap()
        .expect("the range is the end of the text")
        .expect("the format changes the text");
    let mut longer = text.clone();
    longer.apply(transaction).expect("the edit fits");
    assert_eq!(longer.to_string(), "if true\necho a\nend\n# end\n");

    // A descending range stays refused.
    let descending = crate::FormatEdits::new(
        PathBuf::from(DOCUMENT),
        text.version(),
        vec![crate::TextEdit {
            span: SourceSpan::new(far, DocumentPosition::new(0, 0)),
            text: String::new(),
        }],
    );
    assert!(matches!(
        descending.transaction(&text, cursor).unwrap(),
        Err(LspError::MalformedResponse)
    ));
}

#[tokio::test(start_paused = true)]
async fn rejects_a_query_for_an_obsolete_buffer_version() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;
    let stale = text.version();

    edited(&harness, &mut server, &mut text).await;
    harness
        .handle()
        .hover(Path::new(DOCUMENT), stale, DocumentPosition::new(0, 0))
        .expect("the queue is empty");

    // The session never sends a request that describes obsolete content.
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed {
            error: LspError::StaleVersion,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn rejects_an_answer_for_a_buffer_that_changed_meanwhile() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    edited(&harness, &mut server, &mut text).await;
    server
        .respond(&sent["id"], json!({ "contents": "obsolete" }))
        .await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed {
            error: LspError::StaleVersion,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn reports_a_malformed_answer_without_stopping_the_session() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .definition(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/definition").await;
    server.respond(&sent["id"], json!(42)).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed {
            error: LspError::Json(_),
            ..
        }
    ));

    // The session still serves the next request.
    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .respond(&sent["id"], json!({ "contents": "ok" }))
        .await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Hover { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn reports_a_protocol_error_code() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": sent["id"],
            "error": { "code": -32603, "message": "internal" }
        }))
        .await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed {
            error: LspError::Response { code: -32603, .. },
            ..
        }
    ));
}

/// Returns the protocol identity of the next cancellation that the server
/// receives.
async fn cancelled_id(server: &mut MockServer) -> Value {
    server.expect("$/cancelRequest").await["params"]["id"].clone()
}

/// Asserts that the next outcome ends one request as cancelled.
async fn expect_cancelled(harness: &mut Harness, expected: LanguageRequestId) {
    let outcome = harness.next().await;
    assert!(
        matches!(
            outcome,
            LanguageOutcome::Failed {
                request: Some(failed),
                error: LspError::Cancelled,
            } if failed == expected
        ),
        "{outcome:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_hover_and_a_definition_have_no_deadline() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let position = DocumentPosition::new(0, 0);

    harness
        .handle()
        .hover(Path::new(DOCUMENT), text.version(), position)
        .expect("the queue is empty");
    let hover = server.expect("textDocument/hover").await;
    harness
        .handle()
        .definition(Path::new(DOCUMENT), text.version(), position)
        .expect("the queue is empty");
    let definition = server.expect("textDocument/definition").await;
    time::sleep(Duration::from_secs(3_600)).await;

    server.respond(&hover["id"], Value::Null).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Hover { .. }
    ));
    server.respond(&definition["id"], Value::Null).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Definition { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_newer_request_of_one_kind_cancels_the_older_one() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let position = DocumentPosition::new(0, 0);
    let ask = |harness: &Harness| {
        harness
            .handle()
            .hover(Path::new(DOCUMENT), text.version(), position)
            .expect("the queue is empty")
    };

    let older = ask(&harness);
    let first = server.expect("textDocument/hover").await;
    let newer = ask(&harness);
    assert_eq!(cancelled_id(&mut server).await, first["id"]);
    let second = server.expect("textDocument/hover").await;
    expect_cancelled(&mut harness, older).await;

    // The late answer of the cancelled request reaches no caller.
    server.respond(&first["id"], Value::Null).await;
    server.respond(&second["id"], Value::Null).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Hover { request, .. } if request == newer
    ));
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_ends_a_sent_request_and_an_unsent_one() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let position = DocumentPosition::new(0, 0);

    let sent = harness
        .handle()
        .hover(Path::new(DOCUMENT), text.version(), position)
        .expect("the queue is empty");
    let hover = server.expect("textDocument/hover").await;
    harness.handle().withdraw(sent);
    assert_eq!(cancelled_id(&mut server).await, hover["id"]);
    expect_cancelled(&mut harness, sent).await;

    // The session has not read this request when the editor withdraws it.
    let unsent = harness
        .handle()
        .definition(Path::new(DOCUMENT), text.version(), position)
        .expect("the queue is empty");
    harness.handle().withdraw(unsent);
    expect_cancelled(&mut harness, unsent).await;
    harness
        .handle()
        .close(Path::new(DOCUMENT))
        .expect("the queue is empty");
    server.expect("textDocument/didClose").await;
}

#[tokio::test(start_paused = true)]
async fn a_newer_text_cancels_the_pull_that_still_runs() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (mut text, first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;

    // The server never answers, so only the newer text can end each pull.
    edited(&harness, &mut server, &mut text).await;
    assert_eq!(cancelled_id(&mut server).await, first["id"]);
    let second = server.expect("textDocument/diagnostic").await;
    edited(&harness, &mut server, &mut text).await;
    assert_eq!(cancelled_id(&mut server).await, second["id"]);
    let third = server.expect("textDocument/diagnostic").await;

    server
        .respond(
            &third["id"],
            json!({ "kind": "full", "items": [pulled_item("current")] }),
        )
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the newest report");
    };
    assert!(set.is_current(text.version()));
}

#[tokio::test(start_paused = true)]
async fn a_change_pulls_after_the_settle_delay_of_neovim() {
    let (harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (mut text, _first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;

    edited(&harness, &mut server, &mut text).await;
    let changed = time::Instant::now();
    server.expect("$/cancelRequest").await;
    server.expect("textDocument/diagnostic").await;

    // `debounce_text_changes` of Neovim is 150 ms.
    assert_eq!(changed.elapsed().as_millis(), 150);
    drop(harness);
}

#[tokio::test(start_paused = true)]
async fn cancellation_stops_the_session() {
    let (mut harness, mut server) = connected();
    server.handshake().await;

    harness.handle().cancel();

    assert!(matches!(harness.next().await, LanguageOutcome::Stopped));
    harness.task.await.expect("the session task ends cleanly");
}

#[tokio::test(start_paused = true)]
async fn answers_an_unsolicited_server_request() {
    let (harness, mut server) = connected();
    server.handshake().await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 91,
            "method": "workspace/applyEdit",
            "params": { "edit": {} }
        }))
        .await;

    // An unanswered server request stalls the server, so the session always
    // answers. kvim implements no such request, so it reports the method as
    // unknown.
    let answer = server.read_message().await;
    assert_eq!(answer["id"], 91);
    assert_eq!(answer["error"]["code"], -32601);
    drop(harness);
}

/// The attempts of the test below, which is above the former restart bound.
const ATTEMPTS: usize = 6;

#[tokio::test(start_paused = true)]
async fn a_failed_server_stays_down_until_the_editor_asks_for_it() {
    let mut transports = Vec::new();
    for _ in 0..ATTEMPTS {
        // Each mock server closes its streams, so each attempt fails.
        transports.push(pipe().0);
    }
    let mut harness = session(transports, true);

    for attempt in 0..ATTEMPTS {
        assert!(
            matches!(
                harness.next().await,
                LanguageOutcome::Failed { request: None, .. }
            ),
            "attempt {attempt} reports its failure"
        );
        // No attempt follows by itself, so a server that fails at each start
        // cannot run in a loop.
        let quiet = time::timeout(Duration::from_secs(5), harness.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // A question meanwhile ends at once.
        let asked = harness
            .handle()
            .hover(
                Path::new(DOCUMENT),
                buffer("x\n").version(),
                DocumentPosition::new(0, 0),
            )
            .expect("the queue is empty");
        assert!(matches!(
            harness.next().await,
            LanguageOutcome::Failed { request: Some(ended), error: LspError::Stopped } if ended == asked
        ));
        harness.handle().revive().expect("the queue is empty");
    }
    // The prepared transports are used up, which reads as a missing program.
    assert!(matches!(harness.next().await, LanguageOutcome::Unavailable));
    harness.stop();
    assert!(matches!(harness.next().await, LanguageOutcome::Stopped));
    harness.task.await.expect("the session task ends cleanly");
}

#[tokio::test(start_paused = true)]
async fn restarts_and_serves_the_reopened_document() {
    let (first_transport, first_server) = pipe();
    let (second_transport, mut second_server) = pipe();
    let mut harness = session(vec![first_transport, second_transport], true);
    let mut first_server = first_server;
    first_server.handshake().await;
    drop(first_server);

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed { .. }
    ));
    harness.handle().revive().expect("the queue is empty");

    // The new server holds no document, so the editor opens its buffer again.
    second_server.handshake().await;
    assert!(matches!(harness.next().await, LanguageOutcome::Restarted));
    let text = opened(&harness, &mut second_server, "fn main() {}\n").await;
    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = second_server.expect("textDocument/hover").await;
    second_server
        .respond(&sent["id"], json!({ "contents": "restarted" }))
        .await;

    let LanguageOutcome::Hover { markup, .. } = harness.next().await else {
        panic!("the restarted session answers the hover");
    };
    assert_eq!(
        markup.map(|markup| markup.text).as_deref(),
        Some("restarted")
    );
}

#[tokio::test(start_paused = true)]
async fn rejects_a_document_outside_the_workspace_root() {
    let (mut harness, mut server) = connected();
    server.handshake().await;

    harness
        .handle()
        .open(
            Path::new("/etc/passwd"),
            buffer("root\n").version(),
            Arc::from("root\n"),
        )
        .expect("the queue is empty");

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Refused {
            error: LspError::PathEscape,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn every_buffer_of_a_language_has_its_document_at_the_server() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    // The former bound was 64 documents, and the editor holds more buffers
    // than that.
    let documents = 129;
    for index in 0..documents {
        let path = PathBuf::from(format!("{ROOT}/src/file{index}.rs"));
        harness
            .handle()
            .open(&path, buffer("\n").version(), Arc::from("\n"))
            .expect("the queue holds one request");
        let opened = server.expect("textDocument/didOpen").await;
        assert_eq!(
            opened["params"]["textDocument"]["uri"],
            format!("file://{ROOT}/src/file{index}.rs")
        );
    }

    // The last document answers a question, so the session holds it.
    let last = PathBuf::from(format!("{ROOT}/src/file{}.rs", documents - 1));
    let asked = harness
        .handle()
        .hover(&last, buffer("\n").version(), DocumentPosition::new(0, 0))
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .respond(&sent["id"], json!({ "contents": "held" }))
        .await;
    let LanguageOutcome::Hover { request, .. } = harness.next().await else {
        panic!("no refusal reaches the editor");
    };
    assert_eq!(request, asked);
}

#[tokio::test(start_paused = true)]
async fn the_request_queue_takes_every_request_without_waiting() {
    let (transport, mut server) = pipe();
    let harness = session(vec![transport], true);
    // The session waits for the handshake, so it reads no editor request yet.
    server.expect("initialize").await;

    // The queue has no fixed size (D-022), so no request meets a refusal.
    for _ in 0..500 {
        harness
            .handle()
            .close(Path::new(DOCUMENT))
            .expect("the queue holds the request");
    }
}

#[tokio::test(start_paused = true)]
async fn a_publication_above_the_former_count_is_complete() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    opened(&harness, &mut server, "fn main() {}\n").await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": DOCUMENT_URI,
                "version": 1,
                "diagnostics": vec![pulled_item("many"); 1_025],
            }
        }))
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes every diagnostic");
    };
    assert_eq!(set.diagnostics().len(), 1_025);
}

#[tokio::test(start_paused = true)]
async fn a_definition_above_the_former_count_keeps_every_location() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .definition(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/definition").await;
    let location = json!({
        "uri": DOCUMENT_URI,
        "range": { "start": { "line": 0, "character": 0 },
                   "end": { "line": 0, "character": 1 } }
    });
    server
        .respond(&sent["id"], json!(vec![location; 129]))
        .await;

    let LanguageOutcome::Definition { locations, .. } = harness.next().await else {
        panic!("the session publishes the locations");
    };
    assert_eq!(locations.len(), 129);
}

#[tokio::test(start_paused = true)]
async fn a_hover_text_above_the_former_count_is_complete() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    let long = "h".repeat(16 * 1024 + 1);
    server
        .respond(&sent["id"], json!({ "contents": long }))
        .await;

    let LanguageOutcome::Hover {
        markup: Some(markup),
        ..
    } = harness.next().await
    else {
        panic!("the session publishes the hover text");
    };
    assert_eq!(markup.text.len(), long.len());
    // The float scrolls, so the document keeps the complete answer.
    let MarkupBody::Prose(prose) = markup.document.blocks()[0].body() else {
        panic!("the answer is one paragraph");
    };
    assert_eq!(prose.text().len(), long.len());
}

#[tokio::test(start_paused = true)]
async fn an_answer_of_many_format_edits_becomes_one_formatting() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    harness
        .handle()
        .format(Path::new(DOCUMENT), text.version())
        .expect("the queue is empty");
    let sent = server.expect("textDocument/formatting").await;
    let edit = json!({
        "range": { "start": { "line": 0, "character": 0 },
                   "end": { "line": 0, "character": 0 } },
        "newText": ""
    });
    // The former bound was 4,096 edits. The message bound covers the answer
    // now (D-022).
    server.respond(&sent["id"], json!(vec![edit; 5_000])).await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Formatting { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_synchronization_of_many_changes_reaches_the_server() {
    let (harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    let change = ContentChange {
        span: SourceSpan::new(DocumentPosition::new(0, 0), DocumentPosition::new(0, 0)),
        text: String::new(),
    };
    // The former bound was 4,096 changes (D-022).
    harness
        .handle()
        .change(Path::new(DOCUMENT), text.version(), vec![change; 5_000])
        .expect("the queue is empty");

    let changed = server.expect("textDocument/didChange").await;
    assert!(changed["params"]["contentChanges"].is_array());
}

/// Returns the grammar that every test language reuses.
///
/// The tests exercise the session, not a grammar, so each one borrows
/// the bundled Rust grammar instead of adding a second one.
fn test_grammar() -> Grammar {
    RustAdapter::new().grammar()
}

/// The extensions of the serverless test language.
static SERVERLESS_EXTENSIONS: [&str; 1] = ["kv"];

/// The catalog entry of the serverless test language.
static SERVERLESS_CATALOG: LanguageCatalogEntry =
    LanguageCatalogEntry::new("serverless", test_grammar);

/// The extensions of the two test language.
static TWO_EXTENSIONS: [&str; 1] = ["two"];

/// The catalog entry of the two test language.
static TWO_CATALOG: LanguageCatalogEntry = LanguageCatalogEntry::new("two", test_grammar);

/// The extensions of the gate test language.
static GATE_EXTENSIONS: [&str; 1] = ["gate"];

/// The catalog entry of the gate test language.
static GATE_CATALOG: LanguageCatalogEntry = LanguageCatalogEntry::new("gate", test_grammar);

/// The extensions of the unused test language.
static UNUSED_EXTENSIONS: [&str; 1] = ["unused"];

/// The catalog entry of the unused test language.
static UNUSED_CATALOG: LanguageCatalogEntry = LanguageCatalogEntry::new("unused", test_grammar);

/// One adapter that serves a language without a language server.
#[derive(Clone, Copy, Debug)]
struct ServerlessAdapter;

static SERVERLESS_PROFILE: LanguageServiceProfile = LanguageServiceProfile::new(
    "serverless",
    "1",
    &["serverless"],
    &SERVERLESS_EXTENSIONS,
    &[],
    &[],
);

impl LanguageAdapter for ServerlessAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        &SERVERLESS_CATALOG
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        &SERVERLESS_PROFILE
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(Some("#"), None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &TEST_INDENT_SCOPES,
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &['}'],
        }
    }
}

static SERVERLESS: ServerlessAdapter = ServerlessAdapter;

/// One registry whose only language declares no server.
static SERVERLESS_REGISTRY: [&dyn LanguageAdapter; 1] = [&SERVERLESS];

#[test]
fn a_language_without_a_server_leaves_the_editor_usable() {
    let mut services = LanguageServices::new(
        LanguageRegistry::new(&SERVERLESS_REGISTRY).expect("the test registry is valid"),
        PathBuf::from(ROOT),
        EditorSettings::default(),
    )
    .expect("the root is absolute");

    // Neither path starts a process, and neither failure stops the editor.
    assert!(matches!(
        services.sessions(Path::new("/workspace/notes.kv")),
        Err(LspError::NoServerDeclared)
    ));
    assert!(matches!(
        services.sessions(Path::new("/workspace/notes.txt")),
        Err(LspError::UnsupportedPath)
    ));
    assert!(services.try_recv().is_none());
}

/// The adapter that declares two servers, neither of which is installed.
///
/// The two programs carry a name that no host provides, so every start reports
/// [`LanguageOutcome::Unavailable`] without running a program of the host
/// system.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TwoServerAdapter;

/// The two servers of [`TwoServerAdapter`], in declaration order.
static TWO_SERVERS: [LanguageServerDeclaration; 2] = [
    LanguageServerDeclaration {
        id: "first",
        program: "kvim-absent-language-server-first",
        args: &[],
        language_id: "two",
        formatting: ServerFormatting::Enabled,
        root_markers: &[],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
    LanguageServerDeclaration {
        id: "second",
        program: "kvim-absent-language-server-second",
        args: &[],
        language_id: "two",
        formatting: ServerFormatting::Disabled,
        root_markers: &[],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
];

/// Returns the empty initialization options of a test declaration.
fn no_options(_settings: kvim_settings::LanguageSettings) -> Value {
    json!({})
}

static TWO_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("two", "1", &["two"], &TWO_EXTENSIONS, &[], &TWO_SERVERS);

impl LanguageAdapter for TwoServerAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        &TWO_CATALOG
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        &TWO_PROFILE
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(Some("#"), None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &TEST_INDENT_SCOPES,
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &['}'],
        }
    }
}

static TWO_SERVER: TwoServerAdapter = TwoServerAdapter;

/// One registry whose only language declares two servers.
static TWO_SERVER_REGISTRY: [&dyn LanguageAdapter; 1] = [&TWO_SERVER];

#[tokio::test(start_paused = true)]
async fn one_failing_server_leaves_the_other_server_of_the_language_running() {
    let mut services = LanguageServices::new(
        LanguageRegistry::new(&TWO_SERVER_REGISTRY).expect("the test registry is valid"),
        PathBuf::from(ROOT),
        EditorSettings::default(),
    )
    .expect("the root is absolute");
    let path = Path::new("/workspace/notes.two");

    // One path starts one session for each declaration, in declaration order.
    let ids: Vec<LanguageServerId> = services
        .sessions(path)
        .expect("both sessions start")
        .iter()
        .map(|handle| handle.id())
        .collect();
    assert_eq!(
        ids,
        [
            LanguageServerId::new("two", 0, "first"),
            LanguageServerId::new("two", 1, "second"),
        ]
    );

    // The first server proves missing. Only its own session becomes
    // unavailable, so the language keeps the second server.
    let first = next_unavailable(&mut services).await;
    let running: Vec<LanguageServerId> = services
        .sessions(path)
        .expect("the second session still serves the path")
        .iter()
        .map(|handle| handle.id())
        .collect();
    assert_eq!(running.len(), 1);
    assert_ne!(running[0], first);

    // Only after every server proves missing does the language lose its
    // service, and no request starts a recorded server by itself.
    next_unavailable(&mut services).await;
    assert!(matches!(
        services.sessions(path),
        Err(LspError::NotInstalled)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_missing_server_is_looked_for_again_when_a_file_of_its_language_loads() {
    let mut services = LanguageServices::new(
        LanguageRegistry::new(&TWO_SERVER_REGISTRY).expect("the test registry is valid"),
        PathBuf::from(ROOT),
        EditorSettings::default(),
    )
    .expect("the root is absolute");
    let path = Path::new("/workspace/notes.two");
    assert_eq!(services.sessions(path).expect("both start").len(), 2);
    next_unavailable(&mut services).await;
    next_unavailable(&mut services).await;
    assert!(matches!(
        services.sessions(path),
        Err(LspError::NotInstalled)
    ));
    assert_eq!(services.session_count(), 2);

    // The user can install a program while kvim runs, so the load of a file
    // looks again. The requests reach the new attempts from this call on.
    services.revive(path);
    assert_eq!(services.sessions(path).expect("both start again").len(), 2);
    assert_eq!(services.session_count(), 2, "no second session starts");
    next_unavailable(&mut services).await;
    next_unavailable(&mut services).await;
    assert!(matches!(
        services.sessions(path),
        Err(LspError::NotInstalled)
    ));
}

/// Waits for the next server that reports that it is not installed.
async fn next_unavailable(services: &mut LanguageServices) -> LanguageServerId {
    loop {
        let event = time::timeout(TEST_DEADLINE, services.recv())
            .await
            .expect("a missing server reports its state before the test deadline")
            .expect("the result queue stays open");
        if matches!(event.outcome, LanguageOutcome::Unavailable) {
            return event.server;
        }
    }
}

/// The workspace root of the root-marker tests.
///
/// The directory of this crate is a real workspace root. Every build of this
/// test holds its `Cargo.toml` file and its `src` directory, so one root proves
/// the file shape and the directory shape of a marker.
const MARKER_ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// One marker name that no workspace root of this repository holds.
const ABSENT_MARKER: &str = "kvim-absent-root-marker";

/// The adapter that covers every root-marker case in one table.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct GatedAdapter;

/// The four servers of [`GatedAdapter`], in declaration order.
static GATED_SERVERS: [LanguageServerDeclaration; 4] = [
    LanguageServerDeclaration {
        id: "file_marker",
        program: "kvim-absent-language-server-file",
        args: &[],
        language_id: "gate",
        formatting: ServerFormatting::Enabled,
        root_markers: &["Cargo.toml"],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
    LanguageServerDeclaration {
        id: "absent_marker",
        program: "kvim-absent-language-server-absent",
        args: &[],
        language_id: "gate",
        formatting: ServerFormatting::Disabled,
        root_markers: &[ABSENT_MARKER],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
    LanguageServerDeclaration {
        id: "directory_marker",
        program: "kvim-absent-language-server-directory",
        args: &[],
        language_id: "gate",
        formatting: ServerFormatting::Disabled,
        root_markers: &["src"],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
    LanguageServerDeclaration {
        id: "no_marker",
        program: "kvim-absent-language-server-none",
        args: &[],
        language_id: "gate",
        formatting: ServerFormatting::Disabled,
        root_markers: &[],
        initialization_options: no_options,
        workspace_settings: None,
        diagnostics_completion: CompletionPolicy::Unsupported,
    },
];

static GATE_PROFILE: LanguageServiceProfile = LanguageServiceProfile::new(
    "gate",
    "1",
    &["gate"],
    &GATE_EXTENSIONS,
    &[],
    &GATED_SERVERS,
);

impl LanguageAdapter for GatedAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        &GATE_CATALOG
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        &GATE_PROFILE
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(Some("#"), None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &TEST_INDENT_SCOPES,
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &['}'],
        }
    }
}

static GATED: GatedAdapter = GatedAdapter;

/// One registry whose only language mixes gated and ungated servers.
static GATED_REGISTRY: [&dyn LanguageAdapter; 1] = [&GATED];

/// The adapter whose one server no workspace of this repository uses.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct UnusedAdapter;

/// The one server of [`UnusedAdapter`], which every workspace gates off.
static UNUSED_SERVERS: [LanguageServerDeclaration; 1] = [LanguageServerDeclaration {
    id: "unused",
    program: "kvim-absent-language-server-unused",
    args: &[],
    language_id: "unused",
    formatting: ServerFormatting::Enabled,
    root_markers: &[ABSENT_MARKER],
    initialization_options: no_options,
    workspace_settings: None,
    diagnostics_completion: CompletionPolicy::Unsupported,
}];

static UNUSED_PROFILE: LanguageServiceProfile = LanguageServiceProfile::new(
    "unused",
    "1",
    &["unused"],
    &UNUSED_EXTENSIONS,
    &[],
    &UNUSED_SERVERS,
);

impl LanguageAdapter for UnusedAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        &UNUSED_CATALOG
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        &UNUSED_PROFILE
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(Some("#"), None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &TEST_INDENT_SCOPES,
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &['}'],
        }
    }
}

static UNUSED: UnusedAdapter = UnusedAdapter;

/// One registry whose only language declares one gated server.
static UNUSED_REGISTRY: [&dyn LanguageAdapter; 1] = [&UNUSED];

#[tokio::test(start_paused = true)]
async fn a_server_starts_only_when_the_workspace_holds_one_of_its_root_markers() {
    let root = PathBuf::from(MARKER_ROOT);
    let mut services = LanguageServices::new(
        LanguageRegistry::new(&GATED_REGISTRY).expect("the test registry is valid"),
        root.clone(),
        EditorSettings::default(),
    )
    .expect("the root is absolute");

    let ids: Vec<LanguageServerId> = services
        .sessions(&root.join("notes.gate"))
        .expect("the workspace uses three of the four declared servers")
        .iter()
        .map(|handle| handle.id())
        .collect();

    // A file marker, a directory marker, and an empty marker table each start
    // their server. The one server whose marker the root does not hold never
    // starts, and every server that starts keeps its own declaration order.
    assert_eq!(
        ids,
        [
            LanguageServerId::new("gate", 0, "file_marker"),
            LanguageServerId::new("gate", 2, "directory_marker"),
            LanguageServerId::new("gate", 3, "no_marker"),
        ]
    );

    // The gated server holds no session, so it takes no part of the session
    // budget that `LSP_SESSIONS_MAX` bounds.
    assert_eq!(services.session_count(), 3);
}

#[test]
fn a_workspace_without_the_root_marker_starts_no_server_of_its_language() {
    let root = PathBuf::from(MARKER_ROOT);
    let mut services = LanguageServices::new(
        LanguageRegistry::new(&UNUSED_REGISTRY).expect("the test registry is valid"),
        root.clone(),
        EditorSettings::default(),
    )
    .expect("the root is absolute");

    // The workspace uses the one declared server of this language nowhere, so
    // the path starts no process and reports a normal state.
    assert!(matches!(
        services.sessions(&root.join("notes.unused")),
        Err(LspError::UnusedInWorkspace)
    ));
    assert_eq!(services.session_count(), 0);
    assert!(services.try_recv().is_none());
}

/// Sends one `$/progress` notification from the mock server.
async fn send_progress(server: &mut MockServer, token: &Value, value: Value) {
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "$/progress",
            "params": { "token": token, "value": value },
        }))
        .await;
}

/// Waits for the next progress report of the session.
async fn next_progress(harness: &mut Harness) -> ProgressReport {
    match harness.next().await {
        LanguageOutcome::Progress(report) => report,
        other => panic!("unexpected outcome {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn declares_work_done_progress_and_accepts_the_token_creation() {
    let (mut harness, mut server) = connected();
    let initialize = server.expect("initialize").await;
    // A server sends no progress before the client declares the capability.
    assert_eq!(
        initialize["params"]["capabilities"]["window"]["workDoneProgress"],
        true
    );
    server
        .respond(
            &initialize["id"],
            json!({ "capabilities": { "positionEncoding": "utf-8" } }),
        )
        .await;
    server.expect("initialized").await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 91,
            "method": "window/workDoneProgress/create",
            "params": { "token": "index" },
        }))
        .await;
    let answer = server.read_message().await;
    assert_eq!(answer["id"], 91);
    assert_eq!(answer["result"], Value::Null);
    assert!(
        answer.get("error").is_none(),
        "the client accepts the token"
    );
    harness.stop();
}

#[tokio::test(start_paused = true)]
async fn publishes_the_begin_report_and_end_of_one_progress_token() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let token = json!("rustAnalyzer/Indexing");

    send_progress(
        &mut server,
        &token,
        json!({ "kind": "begin", "title": "Indexing", "message": "start" }),
    )
    .await;
    let begin = next_progress(&mut harness).await;
    assert_eq!(begin.token.get(), "rustAnalyzer/Indexing");
    assert_eq!(begin.server, "mock-server");
    assert_eq!(begin.generation, SessionGeneration::FIRST);
    assert_eq!(
        begin.stage,
        ProgressStage::Begin {
            title: "Indexing".to_owned(),
            message: Some("start".to_owned()),
            percentage: None,
        }
    );

    send_progress(
        &mut server,
        &token,
        json!({ "kind": "report", "message": "Building compile-time-deps" }),
    )
    .await;
    assert_eq!(
        next_progress(&mut harness).await.stage,
        ProgressStage::Report {
            message: Some("Building compile-time-deps".to_owned()),
            percentage: None,
        }
    );

    send_progress(&mut server, &token, json!({ "kind": "end" })).await;
    assert_eq!(
        next_progress(&mut harness).await.stage,
        ProgressStage::End { message: None }
    );
}

#[tokio::test(start_paused = true)]
async fn publishes_the_reported_percentage_and_drops_one_outside_its_range() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    // An integer token reaches the same identity as a string token.
    let token = json!(7);

    send_progress(
        &mut server,
        &token,
        json!({ "kind": "begin", "title": "Indexing", "percentage": 42 }),
    )
    .await;
    let begin = next_progress(&mut harness).await;
    assert_eq!(begin.token.get(), "7");
    assert_eq!(
        begin.stage,
        ProgressStage::Begin {
            title: "Indexing".to_owned(),
            message: None,
            percentage: ProgressPercentage::new(42),
        }
    );

    send_progress(
        &mut server,
        &token,
        json!({ "kind": "report", "percentage": 250 }),
    )
    .await;
    assert_eq!(
        next_progress(&mut harness).await.stage,
        ProgressStage::Report {
            message: None,
            percentage: None,
        },
        "a percentage outside the protocol range reports no completion"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_that_sends_no_progress_publishes_no_report() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .respond(&sent["id"], json!({ "contents": "quiet" }))
        .await;

    // The hover answer is the first outcome, so no progress preceded it.
    let LanguageOutcome::Hover { markup, .. } = harness.next().await else {
        panic!("the session answers the hover without any progress report");
    };
    assert_eq!(markup.map(|markup| markup.text).as_deref(), Some("quiet"));
}

#[tokio::test(start_paused = true)]
async fn a_progress_value_that_carries_no_stage_reports_nothing_and_never_fails() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    // The same method carries the partial results of a request, whose value
    // holds no work-done stage. Progress is decoration, so the session drops
    // every unreadable report instead of reporting a failure.
    send_progress(
        &mut server,
        &json!("partial"),
        json!([{ "uri": "file:///x" }]),
    )
    .await;
    send_progress(&mut server, &json!("partial"), json!({ "kind": "future" })).await;

    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    server
        .respond(&sent["id"], json!({ "contents": "still alive" }))
        .await;

    let LanguageOutcome::Hover { markup, .. } = harness.next().await else {
        panic!("the session drops the unreadable reports and answers the hover");
    };
    assert_eq!(
        markup.map(|markup| markup.text).as_deref(),
        Some("still alive")
    );
}

#[tokio::test(start_paused = true)]
async fn a_restart_during_progress_reports_a_later_generation() {
    let (first_transport, first_server) = pipe();
    let (second_transport, mut second_server) = pipe();
    let mut harness = session(vec![first_transport, second_transport], true);
    let mut first_server = first_server;
    first_server.handshake().await;
    send_progress(
        &mut first_server,
        &json!("index"),
        json!({ "kind": "begin", "title": "Indexing" }),
    )
    .await;
    let before = next_progress(&mut harness).await;
    assert_eq!(before.generation, SessionGeneration::FIRST);

    // The server ends while the operation still runs.
    drop(first_server);
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Failed { .. }
    ));
    harness.handle().revive().expect("the queue is empty");

    second_server.handshake().await;
    assert!(matches!(harness.next().await, LanguageOutcome::Restarted));
    send_progress(
        &mut second_server,
        &json!("index"),
        json!({ "kind": "begin", "title": "Indexing" }),
    )
    .await;
    let after = next_progress(&mut harness).await;
    // The new attempt assigns its own tokens, so the editor drops every report
    // of the attempt that failed.
    assert_eq!(after.generation, SessionGeneration::FIRST.next());
    assert!(after.generation > before.generation);
}

/// Opens the test document on a pull session and reads the first pull.
///
/// A pull session asks for a new document at once, so the request follows the
/// `didOpen` notification. See `docs/language-services.md`.
async fn pull_opened(
    harness: &Harness,
    server: &mut MockServer,
    text: &str,
) -> (TextBuffer, Value) {
    let buffer = opened(harness, server, text).await;
    let pull = server.expect("textDocument/diagnostic").await;
    (buffer, pull)
}

/// One diagnostic of the test document with one message.
fn pulled_item(message: &str) -> Value {
    json!({
        "range": { "start": { "line": 0, "character": 3 },
                   "end": { "line": 0, "character": 7 } },
        "severity": 1,
        "message": message,
    })
}

#[tokio::test(start_paused = true)]
async fn pulls_the_diagnostics_of_a_server_that_publishes_none() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (text, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;

    assert_eq!(pull["params"]["textDocument"]["uri"], DOCUMENT_URI);
    // The request repeats the provider identifier of the capability, and it
    // carries no previous result identifier for a new document.
    assert_eq!(pull["params"]["identifier"], "mock-lint");
    assert_eq!(pull["params"]["previousResultId"], Value::Null);
    server
        .respond(
            &pull["id"],
            json!({
                "kind": "full",
                "resultId": "first",
                "items": [pulled_item("pulled")],
                // The session ignores a related report, because it asks for
                // each open document on its own.
                "relatedDocuments": {
                    "file:///workspace/src/other.rs": { "kind": "full", "items": [] }
                },
            }),
        )
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the pulled diagnostics");
    };
    assert!(set.is_current(text.version()));
    assert_eq!(set.diagnostics().len(), 1);
    assert_eq!(set.diagnostics()[0].message, "pulled");
    // The report names no producer, so the declaration identifier of the
    // session names it.
    assert_eq!(set.diagnostics()[0].source, mock::SERVER.server());
}

/// Publishes one finding of the test document and returns the set.
async fn pushed_set(harness: &mut Harness, server: &mut MockServer) -> DiagnosticSet {
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": DOCUMENT_URI, "diagnostics": [pulled_item("pushed")] },
        }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the pushed finding");
    };
    set
}

#[tokio::test(start_paused = true)]
async fn a_pull_server_states_which_text_its_findings_cover() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (mut text, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    let opened = text.revision();

    let set = pushed_set(&mut harness, &mut server).await;
    assert_eq!(set.report(), ReportState::Owed, "no pull answered yet");
    server
        .respond(&pull["id"], json!({ "kind": "full", "items": [] }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the pulled report");
    };
    assert_eq!(set.report(), ReportState::Covered(opened));

    edited(&harness, &mut server, &mut text).await;
    let set = pushed_set(&mut harness, &mut server).await;
    assert!(set.is_current(text.revision()));
    assert_eq!(set.report(), ReportState::Covered(opened));
    assert!(set.report().is_owed(text.revision()));

    let pull = server.expect("textDocument/diagnostic").await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": pull["id"],
            "error": { "code": -32603, "message": "broken" },
        }))
        .await;
    let LanguageOutcome::PullFailed { path, .. } = harness.next().await else {
        panic!("the session reports the failed pull");
    };
    assert_eq!(path, Path::new(DOCUMENT));
    let set = pushed_set(&mut harness, &mut server).await;
    assert_eq!(set.report(), ReportState::Owed);
}

#[tokio::test(start_paused = true)]
async fn a_push_server_owes_no_report() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    let set = pushed_set(&mut harness, &mut server).await;

    assert_eq!(set.report(), ReportState::Unrequested);
    assert!(!set.report().is_owed(text.revision()));
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_report_keeps_the_previous_diagnostics() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (mut text, first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .respond(
            &first["id"],
            json!({ "kind": "full", "resultId": "first", "items": [pulled_item("kept")] }),
        )
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the first report");
    };
    assert_eq!(set.diagnostics()[0].message, "kept");

    edited(&harness, &mut server, &mut text).await;
    let second = server.expect("textDocument/diagnostic").await;
    // The next pull repeats the recorded identifier, so the server may answer
    // that the previous set still describes the document.
    assert_eq!(second["params"]["previousResultId"], "first");
    server
        .respond(
            &second["id"],
            json!({ "kind": "unchanged", "resultId": "second" }),
        )
        .await;
    // The same findings now describe the newer text.
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the unchanged set again");
    };
    assert!(set.is_current(text.version()));
    assert_eq!(set.diagnostics()[0].message, "kept");

    edited(&harness, &mut server, &mut text).await;
    let third = server.expect("textDocument/diagnostic").await;
    // The unchanged report replaced the recorded identifier, although it
    // carried no items.
    assert_eq!(third["params"]["previousResultId"], "second");
    server
        .respond(
            &third["id"],
            json!({ "kind": "full", "resultId": "third", "items": [pulled_item("later")] }),
        )
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the later report");
    };
    assert_eq!(set.diagnostics()[0].message, "later");
}

#[tokio::test(start_paused = true)]
async fn rejects_a_pulled_report_for_an_obsolete_buffer_version() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (mut text, first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;

    // The buffer moves on while the first pull waits for its answer.
    edited(&harness, &mut server, &mut text).await;
    server
        .respond(
            &first["id"],
            json!({ "kind": "full", "resultId": "first", "items": [pulled_item("obsolete")] }),
        )
        .await;

    let second = server.expect("textDocument/diagnostic").await;
    // The obsolete report never recorded an identifier, because the session
    // rejected the complete answer.
    assert_eq!(second["params"]["previousResultId"], Value::Null);
    server
        .respond(
            &second["id"],
            json!({ "kind": "full", "items": [pulled_item("current")] }),
        )
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the current report");
    };
    assert!(set.is_current(text.version()));
    assert_eq!(set.diagnostics()[0].message, "current");
}

#[tokio::test(start_paused = true)]
async fn a_refresh_request_asks_for_every_open_document_again() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (_text, first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .respond(&first["id"], json!({ "kind": "full", "items": [] }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the first report");
    };
    assert!(set.diagnostics().is_empty());

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "workspace/diagnostic/refresh"
        }))
        .await;

    let answer = server.read_message().await;
    assert_eq!(answer["id"], 77);
    assert_eq!(answer["result"], Value::Null);
    // The refresh means "ask me again", so the session pulls the document once
    // more instead of only answering the request.
    let second = server.expect("textDocument/diagnostic").await;
    assert_eq!(second["params"]["textDocument"]["uri"], DOCUMENT_URI);
    drop(harness);
}

#[tokio::test(start_paused = true)]
async fn a_push_server_receives_no_pull_request() {
    let (mut harness, mut server) = connected();
    // The handshake names no diagnostic provider, so the session keeps the push
    // model of every other declared server.
    server.handshake().await;
    let mut text = opened(&harness, &mut server, "fn main() {}\n").await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": DOCUMENT_URI,
                "version": 1,
                "diagnostics": [pulled_item("pushed")]
            }
        }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the push path still publishes the diagnostics");
    };
    assert_eq!(set.diagnostics()[0].message, "pushed");

    edited(&harness, &mut server, &mut text).await;
    // A pull session would ask after this delay, and a push session sends
    // nothing, so the next message is the close notification.
    time::sleep(LSP_DIAGNOSTIC_PULL_DELAY * 3).await;
    harness
        .handle()
        .close(Path::new(DOCUMENT))
        .expect("the queue is empty");
    server.expect("textDocument/didClose").await;
}

#[tokio::test(start_paused = true)]
async fn answers_the_workspace_configuration_of_a_declared_server() {
    let settings = json!({ "validate": "on", "problems": { "shortenToSingleLine": false } });
    let (harness, mut server) = mock::connected_with_settings(settings);

    let initialize = server.expect("initialize").await;
    // The session declares the capability only while its declaration names
    // settings, so a server without settings never asks.
    assert_eq!(
        initialize["params"]["capabilities"]["workspace"]["configuration"],
        true
    );
    server
        .respond(
            &initialize["id"],
            json!({ "capabilities": { "positionEncoding": "utf-8" } }),
        )
        .await;
    server.expect("initialized").await;
    let pushed = server.expect("workspace/didChangeConfiguration").await;
    assert_eq!(pushed["params"]["settings"]["validate"], "on");

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "workspace/configuration",
            "params": { "items": [
                { "section": "" },
                { "section": "problems.shortenToSingleLine" },
                { "section": "absent" }
            ] }
        }))
        .await;

    let answer = server.read_message().await;
    assert_eq!(answer["id"], 12);
    // An empty section names the complete object, a dotted section names one
    // member, and an unknown section answers the null value.
    assert_eq!(answer["result"][0]["validate"], "on");
    assert_eq!(answer["result"][1], false);
    assert_eq!(answer["result"][2], Value::Null);
    drop(harness);
}

#[tokio::test(start_paused = true)]
async fn reports_the_configuration_request_of_a_server_without_settings() {
    let (harness, mut server) = connected();
    server.handshake().await;

    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "workspace/configuration",
            "params": { "items": [{ "section": "" }] }
        }))
        .await;

    // A declaration that names no settings keeps the present answer, so the
    // server runs with its own defaults and never stalls.
    let answer = server.read_message().await;
    assert_eq!(answer["id"], 13);
    assert_eq!(answer["error"]["code"], -32601);
    drop(harness);
}

/// The shell that runs every child of the standard error tests.
///
/// The child is no language server. The tests drive a real pipe and a real
/// process, which the prepared streams of the mock cannot give.
const SHELL: &str = "/bin/sh";

/// The line that the broken server of the user wrote before it exited.
const SHIM_LINE: &str = "info: `rust-analyzer` is unavailable for the active toolchain";

/// Collects every server report of one session until the session stops.
///
/// The result holds the recorded lines. The queue closes after the last line,
/// because the task that collects the server ends with its standard error.
async fn recorded_output(harness: &mut Harness) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        match harness.next_any().await.outcome {
            LanguageOutcome::Reported(ServerReport::Output(text)) => lines.push(text),
            // The server stays down after its failure, so the test ends it.
            LanguageOutcome::Failed { request: None, .. } => harness.stop(),
            LanguageOutcome::Stopped => break,
            _ => {}
        }
    }
    for event in harness.rest().await {
        if let LanguageOutcome::Reported(ServerReport::Output(text)) = event.outcome {
            lines.push(text);
        }
    }
    lines
}

#[tokio::test(start_paused = true)]
async fn reports_the_start_of_one_server() {
    let (mut harness, mut server) = connected();
    server.handshake().await;

    // The handshake completed, so the session reports the start and the editor
    // records it beside the output of the server.
    assert!(matches!(
        harness.next_any().await.outcome,
        LanguageOutcome::Reported(ServerReport::Started)
    ));
    drop(harness);
}

#[tokio::test]
async fn records_the_standard_error_of_a_server_that_exits_at_once() {
    // The child repeats the failure that this capture exists for: the program
    // names its cause on the standard error and exits at once.
    let mut harness = mock::process_session(
        SHELL,
        &["-c", "printf '%s\\n' \"$1\" >&2; exit 1", "shim", SHIM_LINE],
        PathBuf::from("/"),
    );

    let lines = recorded_output(&mut harness).await;
    assert!(
        lines.iter().any(|line| line == SHIM_LINE),
        "the recorded output names the cause, not {lines:?}"
    );
    harness.task.await.expect("the session task ends cleanly");
}

#[tokio::test]
async fn drains_and_records_a_server_that_writes_a_great_deal() {
    // Every line passes the line bound, and the child writes many lines. A
    // reader that stopped draining would fill the pipe, and the child would
    // never exit, so this test would never reach the stop.
    let line = "x".repeat(LSP_STDERR_LINE_BYTES_MAX * 2);
    let writes = 200;
    let script = format!(
        "count=0; while [ $count -lt {writes} ]; \
         do printf '%s\\n' \"$1\" >&2; count=$((count + 1)); done; exit 1"
    );
    let mut harness =
        mock::process_session(SHELL, &["-c", &script, "flood", &line], PathBuf::from("/"));

    let lines = recorded_output(&mut harness).await;
    assert!(
        lines
            .iter()
            .all(|line| line.len() <= LSP_STDERR_LINE_BYTES_MAX),
        "every recorded line stays inside the line bound"
    );
    let recorded: usize = lines.iter().map(String::len).sum();
    assert_eq!(recorded, line.len() * writes, "no byte is dropped");
    harness.task.await.expect("the session task ends cleanly");
}

/// Returns the answer of one hover `contents` value.
fn answer(contents: &Value) -> Option<MarkupText> {
    hover_contents(
        contents,
        LanguageRegistry::first_release(),
        &mut SyntaxHighlighter::new(),
        &NeverCancelled,
    )
    .expect("the answer reads")
}

#[test]
fn a_markup_block_carries_the_kind_that_it_names() {
    let markdown = answer(&json!({ "kind": "markdown", "value": "`fn main()`" }))
        .expect("the block carries text");
    assert_eq!(markdown.kind, MarkupKind::Markdown);
    assert_eq!(markdown.text, "`fn main()`");

    let plain =
        answer(&json!({ "kind": "plaintext", "value": "a * b" })).expect("the block carries text");
    assert_eq!(plain.kind, MarkupKind::PlainText);
    assert_eq!(plain.text, "a * b");
}

#[test]
fn every_deprecated_marked_string_carries_markdown() {
    // The protocol defines a bare string as markdown, and it defines the
    // pair of a language and a value as one fenced markdown code block.
    let bare = answer(&json!("*emphasis*")).expect("the string carries text");
    assert_eq!(bare.kind, MarkupKind::Markdown);

    let fenced = answer(&json!({ "language": "rust", "value": "fn main()" }))
        .expect("the block carries text");
    assert_eq!(fenced.kind, MarkupKind::Markdown);
    assert_eq!(
        fenced.text, "```rust\nfn main()\n```",
        "the pair of a language and a value is one code block, so the reader writes its fence"
    );

    let array = answer(&json!([
        { "language": "rust", "value": "fn main()" },
        "*emphasis*",
    ]))
    .expect("the array carries text");
    assert_eq!(array.kind, MarkupKind::Markdown);
    assert_eq!(array.text, "```rust\nfn main()\n```\n*emphasis*");
}

#[test]
fn a_deprecated_pair_that_holds_a_fence_keeps_its_whole_value() {
    // CommonMark closes a fence at the first line that holds as many
    // backticks as the opening one, so the fence must be the longer one.
    let fenced = answer(&json!({ "language": "md", "value": "a\n```\nb\n```\nc" }))
        .expect("the block carries text");

    assert_eq!(fenced.text, "````md\na\n```\nb\n```\nc\n````");
    let document = MarkupDocument::parse(&fenced.text);
    assert_eq!(
        document.blocks().len(),
        1,
        "the value stands in one code block: {document:?}"
    );
}

#[test]
fn one_part_of_plain_text_makes_the_whole_answer_plain_text() {
    // A parser that reads plain text as markdown loses the characters that
    // mark up a document, so the safe kind covers the joined text.
    let mixed = answer(&json!([
        "*emphasis*",
        { "kind": "plaintext", "value": "a * b" },
    ]))
    .expect("the array carries text");
    assert_eq!(mixed.kind, MarkupKind::PlainText);
    assert_eq!(mixed.text, "*emphasis*\na * b");
}

#[test]
fn a_kind_that_the_protocol_defines_nowhere_takes_plain_text() {
    // An object that names no kind and no language is no shape of the
    // protocol, and neither is an unknown kind name.
    let nameless = answer(&json!({ "value": "a * b" })).expect("the object carries text");
    assert_eq!(nameless.kind, MarkupKind::PlainText);

    let unknown =
        answer(&json!({ "kind": "html", "value": "a * b" })).expect("the object carries text");
    assert_eq!(unknown.kind, MarkupKind::PlainText);
}

#[test]
fn an_answer_without_text_names_no_markup() {
    assert!(answer(&json!("   ")).is_none());
    assert!(answer(&json!([])).is_none());
    assert!(answer(&json!({ "kind": "markdown" })).is_none());
}

/// Asks one hover question and returns its identity and the sent message.
async fn asked_hover(
    harness: &Harness,
    server: &mut MockServer,
    text: &TextBuffer,
) -> (LanguageRequestId, Value) {
    let request = harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    let sent = server.expect("textDocument/hover").await;
    (request, sent)
}

#[tokio::test(start_paused = true)]
async fn a_reopen_and_a_close_end_every_pending_request_once() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;

    let (first, _) = asked_hover(&harness, &mut server, &text).await;
    harness
        .handle()
        .open(
            Path::new(DOCUMENT),
            text.version(),
            Arc::from("fn main() {}\n"),
        )
        .expect("the queue is empty");
    server.expect("$/cancelRequest").await;
    server.expect("textDocument/didClose").await;
    server.expect("textDocument/didOpen").await;
    let LanguageOutcome::Failed { request, error } = harness.next().await else {
        panic!("the reopen ends the pending request");
    };
    assert_eq!(request, Some(first));
    assert!(matches!(error, LspError::StaleVersion), "{error}");

    let (second, _) = asked_hover(&harness, &mut server, &text).await;
    harness
        .handle()
        .close(Path::new(DOCUMENT))
        .expect("the queue is empty");
    let LanguageOutcome::Failed { request, .. } = harness.next().await else {
        panic!("the close ends the pending request");
    };
    assert_eq!(request, Some(second));
}

#[tokio::test(start_paused = true)]
async fn a_failed_attempt_ends_every_pending_request_once() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let (asked, _) = asked_hover(&harness, &mut server, &text).await;
    drop(server);

    let mut ended = 0;
    loop {
        match harness.next().await {
            LanguageOutcome::Failed { request, .. } if request == Some(asked) => ended += 1,
            // The supervisor reports the failed attempt after the attempt
            // ended every request.
            LanguageOutcome::Failed { request: None, .. } => break,
            _ => {}
        }
    }
    assert_eq!(ended, 1, "the pending request has exactly one outcome");
}

#[tokio::test(start_paused = true)]
async fn an_unusable_notification_is_no_failure_of_the_session() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let (asked, sent) = asked_hover(&harness, &mut server, &text).await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": "file:///elsewhere/lib.rs", "diagnostics": [] },
        }))
        .await;
    server
        .respond(&sent["id"], json!({ "contents": "answer" }))
        .await;

    let LanguageOutcome::Hover { request, .. } = harness.next().await else {
        panic!("a file outside the root that the editor never opened says nothing");
    };
    assert_eq!(request, asked);
}

#[tokio::test(start_paused = true)]
async fn a_document_that_escapes_above_the_former_message_bound_is_sent() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    // Each control character takes six bytes in JSON, so this text is below the
    // file bound and above the former message bound of 8 MiB. The message bound
    // is the protocol limit now, so the document reaches the server.
    let huge = "\u{1}".repeat(2 * 1024 * 1024);
    let other = Path::new("/workspace/src/huge.rs");
    harness
        .handle()
        .open(other, buffer("x\n").version(), Arc::from(huge.as_str()))
        .expect("the queue is empty");
    let opened_huge = server.expect("textDocument/didOpen").await;
    assert_eq!(
        opened_huge["params"]["textDocument"]["uri"],
        "file:///workspace/src/huge.rs"
    );
    assert_eq!(
        opened_huge["params"]["textDocument"]["text"]
            .as_str()
            .map(str::len),
        Some(huge.len())
    );

    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    let (asked, sent) = asked_hover(&harness, &mut server, &text).await;
    server
        .respond(&sent["id"], json!({ "contents": "answer" }))
        .await;
    let LanguageOutcome::Hover { request, .. } = harness.next().await else {
        panic!("the session still serves the other document");
    };
    assert_eq!(request, asked);
}

/// Returns one server status notification.
fn server_status(quiescent: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "experimental/serverStatus",
        "params": { "health": "ok", "quiescent": quiescent },
    })
}

#[tokio::test(start_paused = true)]
async fn an_empty_pull_of_a_loading_server_is_not_published() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    server.send(&server_status(false)).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Load(ServerLoad::Loading)
    ));
    let (_, first) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .respond(
            &first["id"],
            json!({ "kind": "full", "resultId": "loading", "items": [] }),
        )
        .await;
    server.send(&server_status(true)).await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Load(ServerLoad::Ready)
    ));
    // The ready server is asked again, and the empty identifier stands for
    // nothing.
    let second = server.expect("textDocument/diagnostic").await;
    assert_eq!(second["params"]["previousResultId"], Value::Null);
}

#[tokio::test(start_paused = true)]
async fn a_published_and_a_pulled_set_stay_beside_each_other() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (_, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": DOCUMENT_URI, "diagnostics": [pulled_item("checked")] },
        }))
        .await;
    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the pushed set");
    };
    assert_eq!(set.diagnostics().len(), 1);
    server
        .respond(&pull["id"], json!({ "kind": "full", "items": [] }))
        .await;

    let LanguageOutcome::Diagnostics(set) = harness.next().await else {
        panic!("the session publishes the pulled report");
    };
    assert_eq!(set.diagnostics()[0].message, "checked");
}

#[tokio::test(start_paused = true)]
async fn a_failed_pull_is_reported_and_no_empty_set() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    let (_, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": pull["id"],
            "error": { "code": -32603, "message": "broken" },
        }))
        .await;

    assert!(matches!(
        harness.next().await,
        LanguageOutcome::PullFailed {
            error: LspError::Response { code: -32603, .. },
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_no_attempt_takes_ends_once() {
    // No transport exists, so every attempt fails before it reads the queue.
    let mut harness = session(Vec::new(), true);
    let asked = harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            buffer("x\n").version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");

    loop {
        if let LanguageOutcome::Failed {
            request: Some(request),
            ..
        } = harness.next().await
        {
            assert_eq!(request, asked);
            break;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_pull_is_asked_again() {
    // The error of the first pull, and whether the session asks again.
    let cases = [
        (json!({ "code": -32802, "message": "cancelled" }), true),
        (
            json!({ "code": -32802, "message": "cancelled", "data": { "retriggerRequest": true } }),
            true,
        ),
        (
            json!({ "code": -32802, "message": "cancelled", "data": { "retriggerRequest": false } }),
            false,
        ),
        (json!({ "code": -32801, "message": "modified" }), true),
    ];
    for (error, repeats) in cases {
        let (mut harness, mut server) = connected();
        server.handshake_pulling("mock-lint").await;
        let (_, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
        server
            .send(&json!({ "jsonrpc": "2.0", "id": pull["id"], "error": error }))
            .await;

        if !repeats {
            let silent = time::timeout(Duration::from_secs(5), server.read_message()).await;
            assert!(silent.is_err(), "{error}: {silent:?}");
            continue;
        }
        let again = server.expect("textDocument/diagnostic").await;
        server
            .respond(
                &again["id"],
                json!({ "kind": "full", "items": [pulled_item("again")] }),
            )
            .await;
        // Nothing reports the cancellation itself.
        let LanguageOutcome::Diagnostics(set) = harness.next().await else {
            panic!("{error}: the repeated pull publishes its report");
        };
        assert_eq!(set.diagnostics()[0].message, "again");
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_pull_of_a_loading_server_waits_for_the_ready_status() {
    let (mut harness, mut server) = connected();
    server.handshake_pulling("mock-lint").await;
    server.send(&server_status(false)).await;
    assert!(matches!(
        harness.next().await,
        LanguageOutcome::Load(ServerLoad::Loading)
    ));
    let (_, pull) = pull_opened(&harness, &mut server, "fn main() {}\n").await;
    server
        .send(&json!({
            "jsonrpc": "2.0",
            "id": pull["id"],
            "error": { "code": -32802, "message": "cancelled" },
        }))
        .await;

    let silent = time::timeout(Duration::from_secs(5), server.read_message()).await;
    assert!(silent.is_err(), "{silent:?}");
    server.send(&server_status(true)).await;
    server.expect("textDocument/diagnostic").await;
}

#[tokio::test(start_paused = true)]
async fn a_full_result_queue_never_holds_a_cancelled_session() {
    let (transport, mut server) = pipe();
    // The start report fills the one slot, and nothing reads it.
    let (harness, cancellation) = queued_session(transport, 1);
    server.handshake().await;
    let text = opened(&harness, &mut server, "fn main() {}\n").await;
    // The write of this question fails, so the session must report its end.
    server.stop_reading();
    harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue is empty");
    // The paused clock advances only when every task waits, so the session now
    // waits for room in the result queue.
    time::sleep(Duration::from_secs(1)).await;
    cancellation.cancel();

    time::timeout(TEST_DEADLINE, harness.task)
        .await
        .expect("the cancelled session ends")
        .expect("the session task does not panic");
}

#[tokio::test(start_paused = true)]
async fn a_full_result_queue_holds_a_report_only_until_the_session_is_cancelled() {
    use crate::editor::session::LanguageReports;
    use kvim_lsp::ReportSink;
    use tokio_util::sync::CancellationToken;

    let (events, mut received) = tokio::sync::mpsc::channel(1);
    let cancellation = CancellationToken::new();
    let sink = LanguageReports {
        server: crate::mock::SERVER,
        events,
        cancellation: cancellation.clone(),
    };
    // The first fact fills the one slot, and the second waits for room.
    sink.report(ServerReport::Started).await;
    let waiting = tokio::spawn({
        let sink = sink.clone();
        async move { sink.report(ServerReport::Output("second".to_owned())).await }
    });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "a running session waits for room");

    // Cancellation gives the fact up, so the exit of the editor never waits.
    cancellation.cancel();
    time::timeout(TEST_DEADLINE, waiting)
        .await
        .expect("the cancelled sink ends")
        .expect("the sink task does not panic");
    assert!(received.try_recv().is_ok(), "the first fact stays queued");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_stops_reading_never_holds_the_session() {
    let (mut harness, mut server) = connected();
    server.handshake().await;
    // The server reads nothing from here, and this text is larger than its
    // pipe, so the rest of the open waits for the server.
    let text = buffer(&"x".repeat(2 * mock::PIPE_BYTES));
    harness
        .handle()
        .open(
            Path::new(DOCUMENT),
            text.version(),
            Arc::from(text.to_string()),
        )
        .expect("the queue is empty");
    let hover = harness
        .handle()
        .hover(
            Path::new(DOCUMENT),
            text.version(),
            DocumentPosition::new(0, 0),
        )
        .expect("the queue has room");

    // The session still serves the editor: a withdrawn question ends.
    harness.handle().withdraw(hover);
    expect_cancelled(&mut harness, hover).await;

    // The end of the session does not wait for the server either.
    harness.stop();
    assert!(matches!(harness.next().await, LanguageOutcome::Stopped));
    time::timeout(TEST_DEADLINE, harness.task)
        .await
        .expect("the session ends while the server reads nothing")
        .expect("the session task does not panic");
    drop(server);
}
