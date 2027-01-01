use kvim_core::{
    LineEnding, MemoryPages, NotResident, PageNumber, PageSource, PagedText, TextRead,
};

use super::*;

/// A page source whose file is gone.
#[derive(Debug)]
struct NoPages;

impl PageSource for NoPages {
    fn page(&self, _page: PageNumber) -> TextRead<Arc<[u8]>> {
        Err(NotResident)
    }
}

fn paged(text: &[u8], source: Arc<dyn PageSource>) -> TextBuffer {
    let pages = MemoryPages::new(text);
    let mut paged = PagedText::new(pages.index(), source, LineEnding::Lf);
    paged.finish_load();
    TextBuffer::paged(paged)
}

#[test]
fn a_snapshot_of_a_large_buffer_builds_its_text_once() {
    let pages = Arc::new(MemoryPages::new(b"one\ntwo\n"));
    let text = DocumentText::snapshot(paged(b"one\ntwo\n", pages));
    let shared = text.clone();
    assert_eq!(shared.built(), None);
    assert_eq!(text.build().as_deref(), Some("one\ntwo\n"));
    assert_eq!(shared.built().as_deref(), Some("one\ntwo\n"));
    assert_eq!(text, shared);
}

#[test]
fn a_page_that_cannot_be_read_builds_no_text() {
    let text = DocumentText::snapshot(paged(b"one\n", Arc::new(NoPages)));
    assert_eq!(text.build(), None);
    assert_eq!(text.built(), None);
}

#[test]
fn a_rope_without_a_line_keeps_its_line_ending() {
    let buffer = TextBuffer::from_text("");
    let text = DocumentText::snapshot(buffer.clone());
    assert_eq!(text.build().as_deref(), Some(buffer.to_string().as_str()));
}

#[test]
fn equal_built_texts_are_equal() {
    assert_eq!(
        DocumentText::from("text".to_owned()),
        DocumentText::from(Arc::<str>::from("text"))
    );
    assert_ne!(
        DocumentText::from("one".to_owned()),
        DocumentText::snapshot(TextBuffer::from_text("one"))
    );
}
