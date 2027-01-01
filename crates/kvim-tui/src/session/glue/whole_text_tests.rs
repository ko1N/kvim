//! Tests of the present-size rule with a session: each service on both sides
//! of the threshold.

use kvim_language::WholeTextService;
use kvim_runtime::ProcessInput;
use kvim_terminal::KeyCode;
use kvim_workspace::ExternalChange;

use super::*;
use crate::language::LanguageRequest;
use crate::session::test_support::*;

/// Takes every queued language request and lets the services accept it.
fn accepted_requests(session: &mut Session) -> Vec<LanguageRequest> {
    let mut requests = Vec::new();
    while let Some(request) = session.take_language_request() {
        let _ = session.apply_language_dispatch(&request, Ok(Vec::new()));
        requests.push(request);
    }
    requests
}

#[test]
fn a_whole_file_that_grows_above_the_threshold_closes_its_document_until_it_shrinks() {
    let (_directory, path, mut session) =
        opened_file("whole-text-server", "main.rs", "fn f() {}\n");
    let opened = accepted_requests(&mut session);
    let Some(LanguageRequest::Open { text, .. }) = opened
        .iter()
        .find(|request| matches!(request, LanguageRequest::Open { .. }))
    else {
        panic!("the load opens its document, not {opened:?}");
    };
    assert_eq!(text.built(), None, "the loop builds no text");
    assert_eq!(text.build().as_deref(), Some("fn f() {}\n"));
    session.env.settings.files.large_file_bytes = 12;

    press(&mut session, 'i');
    type_keys(&mut session, "ab");
    assert!(
        accepted_requests(&mut session)
            .iter()
            .all(|request| !matches!(request, LanguageRequest::Close { .. })),
        "12 bytes stay within 12"
    );
    type_keys(&mut session, "c");
    let closed = accepted_requests(&mut session);
    assert!(
        matches!(closed.as_slice(), [LanguageRequest::Close { path: closed }] if *closed == path),
        "the growth closes the document once, not {closed:?}"
    );
    assert!(
        message(&session)
            .starts_with("the buffer holds 13 bytes, above the large-file threshold of 12")
    );
    type_keys(&mut session, "d");
    assert!(
        accepted_requests(&mut session).is_empty(),
        "no change reaches a closed document"
    );

    // A question names the refusal instead of a missing server.
    press_code(&mut session, KeyCode::Esc);
    type_keys(&mut session, " k");
    assert!(message(&session).starts_with("no language server: the buffer holds 14 bytes"));
    assert!(accepted_requests(&mut session).is_empty());

    press(&mut session, 'u');
    let reopened = accepted_requests(&mut session);
    let Some(LanguageRequest::Open { text, .. }) = reopened
        .iter()
        .find(|request| matches!(request, LanguageRequest::Open { .. }))
    else {
        panic!("the shrink opens the document again, not {reopened:?}");
    };
    assert_eq!(text.build().as_deref(), Some("fn f() {}\n"));
    assert_eq!(message(&session), BELOW_NOTE);
}

#[test]
fn a_save_formats_up_to_the_threshold_and_not_above_it() {
    let (_directory, _path, mut session) = opened_file("whole-text-format", "flake.nix", "{ }\n");
    session.env.settings.files.large_file_bytes = 4;
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    let request = session
        .take_format_request()
        .expect("a buffer at the threshold formats");
    let input = request
        .command()
        .stdin_source
        .as_ref()
        .and_then(ProcessInput::build);
    assert_eq!(
        input.as_deref(),
        Some(&b"{ }\n"[..]),
        "a worker builds the input"
    );
    let _ = session.apply_format_result(request.publish(&clipboard_output("{ }\n")));
    run_file_request(&mut session);

    session.env.settings.files.large_file_bytes = 3;
    press(&mut session, 'x');
    press_ctrl(&mut session, 's');
    refuse_language_requests(&mut session);
    assert!(
        session.take_format_request().is_none(),
        "a buffer above it saves without a format"
    );
    assert!(session.take_file_request().is_some(), "the save goes on");
}

#[test]
fn a_whole_file_above_the_threshold_merges_no_outside_change() {
    let (directory, path, mut session) =
        opened_file("whole-text-merge", "main.rs", "one\ntwo\nthree\n");
    press(&mut session, 'i');
    type_keys(&mut session, "x");
    press_code(&mut session, KeyCode::Esc);
    session.env.settings.files.large_file_bytes = 8;
    let text = session.buffer().snapshot();
    assert!(
        session
            .whole_text_refusal(&text, WholeTextService::Merge)
            .is_some()
    );

    std::fs::write(&path, "one\ntwo\nthree\nfour\n").expect("the file is writable");
    run_watch_reload(&mut session, &directory.path);

    assert_eq!(
        session.buffer().to_string(),
        "xone\ntwo\nthree\n",
        "the unsaved text stays"
    );
    assert_eq!(external(&session), Some(ExternalChange::Changed));
}
