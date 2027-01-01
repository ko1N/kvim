use std::sync::Arc;

use kvim_core::{LineEnding, MemoryPages, PagedText};

use super::*;

fn paged(text: &[u8], loaded: bool) -> TextBuffer {
    let pages = MemoryPages::new(text);
    let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    if loaded {
        paged.finish_load();
    }
    TextBuffer::paged(paged)
}

#[test]
fn a_buffer_at_the_threshold_keeps_each_service() {
    let buffer = TextBuffer::from_text("abcd\n");
    for service in [
        WholeTextService::LanguageServer,
        WholeTextService::Formatter,
        WholeTextService::CommitMarks,
        WholeTextService::Merge,
    ] {
        assert_eq!(whole_text_service(service, &buffer, 5), Ok(()));
        let refusal = whole_text_service(service, &buffer, 4).expect_err("5 bytes pass 4");
        assert_eq!(refusal.service, service);
        assert_eq!(refusal.cause, LargeTextCause::Above { bytes: 5 });
        assert!(refusal.to_string().starts_with(&service.to_string()));
    }
}

#[test]
fn a_large_buffer_below_the_threshold_gets_its_services() {
    let buffer = paged(b"one\ntwo\n", true);
    assert_eq!(
        whole_text_service(WholeTextService::LanguageServer, &buffer, 8),
        Ok(())
    );
}

#[test]
fn a_large_buffer_whose_load_runs_has_no_service() {
    let buffer = paged(b"one\n", false);
    let refusal = whole_text_service(WholeTextService::Formatter, &buffer, 1024)
        .expect_err("the end of the file is not known");
    assert_eq!(refusal.cause, LargeTextCause::Loading);
}
