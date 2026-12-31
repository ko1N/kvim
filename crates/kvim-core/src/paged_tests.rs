use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::{BufferBytesMax, MemoryPages, PAGE_BYTES, TextBuffer, TextChange};

/// A source that holds no page.
#[derive(Debug)]
struct NoPages;

impl PageSource for NoPages {
    fn page(&self, _: PageNumber) -> TextRead<Arc<[u8]>> {
        Err(NotResident)
    }
}

/// A source that counts its page reads.
#[derive(Debug)]
struct Counting {
    pages: MemoryPages,
    reads: AtomicUsize,
}

impl PageSource for Counting {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.pages.page(page)
    }
}

fn loaded(text: &str) -> PagedText {
    let pages = MemoryPages::new(text.as_bytes());
    let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::detect(text));
    paged.finish_load();
    paged
}

fn edit(start: usize, end: usize, text: &str) -> EditTransaction {
    let start = CharPosition::from_validated(start);
    let range = CharRange::new(start, CharPosition::from_validated(end)).unwrap();
    EditTransaction::single(start, TextChange::replace(range, text))
}

/// Compares every conversion of the positions around each page edge, and of
/// each line, with the rope of the same text.
fn assert_agrees(paged: &PagedText, text: &str) {
    let rope = TextBuffer::from_text(text, BufferBytesMax::default()).unwrap();
    assert_eq!(paged.text().unwrap(), rope.to_string());
    assert_eq!(paged.len_bytes(), rope.len_bytes());
    assert_eq!(paged.len_chars(), rope.len_chars());
    assert_eq!(paged.line_count(), rope.line_count());
    let near_edges = (0..=rope.len_bytes())
        .filter(|offset| offset % PAGE_BYTES < 6 || offset % PAGE_BYTES > PAGE_BYTES - 6);
    for offset in near_edges.chain([rope.len_bytes()]) {
        let expected = rope.byte_offset(offset).unwrap();
        assert_eq!(
            paged.byte_offset(offset).unwrap(),
            expected,
            "byte {offset}"
        );
        let Ok(offset) = expected else {
            continue;
        };
        let position = rope.byte_to_char(offset).unwrap();
        assert_eq!(paged.byte_to_char(offset).unwrap(), position);
        assert_eq!(paged.char_to_byte(position).unwrap(), offset);
        let line = rope.char_to_line(position).unwrap();
        assert_eq!(paged.char_to_line(position).unwrap(), line);
        if line.get() < rope.line_count() {
            let column = rope.char_to_column(position).unwrap();
            assert_eq!(paged.char_to_column(position).unwrap(), column);
        }
    }
    // A sample bounds the cost: each line read scans a page.
    let step = (rope.line_count() / 200).max(1);
    let last = rope.line_count() - 1;
    let lines = (0..rope.line_count()).step_by(step).chain([last]);
    for line in lines.map(LineIndex::from_validated) {
        assert_eq!(
            paged.line_start(line).unwrap(),
            rope.line_start(line).unwrap()
        );
        assert_eq!(
            paged.line_text(line).unwrap(),
            rope.line_text(line).unwrap()
        );
        assert_eq!(
            paged.line_len_chars(line).unwrap(),
            rope.line_len_chars(line).unwrap()
        );
    }
}

/// A text whose first page ends inside a character and whose second page
/// ends between `\r` and `\n`.
fn text_with_split_pages() -> String {
    let mut text = "first\r\nsecond line\n".to_owned();
    text.push_str(&"a".repeat(PAGE_BYTES - text.len() - 1));
    text.push_str("\u{20ac}rest\n");
    text.push_str(&"b".repeat(2 * PAGE_BYTES - text.len() - 1));
    text.push_str("\r\nlast \u{1f600} line");
    assert!(!text.is_char_boundary(PAGE_BYTES));
    assert_eq!(&text[2 * PAGE_BYTES - 1..=2 * PAGE_BYTES], "\r\n");
    text
}

#[test]
fn a_page_that_splits_a_character_or_a_line_ending_reads_as_the_rope_does() {
    let text = text_with_split_pages();
    let paged = loaded(&text);
    assert_agrees(&paged, &text);
    assert_eq!(paged.line_ending(), LineEnding::Crlf);
    // The load added the line ending that the file lacks.
    assert!(paged.text().unwrap().ends_with("line\r\n"));
    assert!(matches!(
        paged.pieces().last(),
        Some(PieceSpan::Added { .. })
    ));
}

#[test]
fn edits_at_the_page_edges_agree_with_the_rope_and_undo_restores_each_state() {
    let text = text_with_split_pages();
    let mut paged = loaded(&text);
    let mut rope = TextBuffer::from_text(&text, BufferBytesMax::default()).unwrap();
    let edge = rope
        .byte_to_char(rope.byte_offset(PAGE_BYTES - 1).unwrap().unwrap())
        .unwrap()
        .get();
    let edits = [
        edit(edge, edge + 1, "\u{e9}\r\n"),
        edit(0, 5, ""),
        edit(edge + 40, edge + 40, &"long\n".repeat(PAGE_BYTES / 3)),
        edit(3, edge + 9, "x"),
    ];
    let mut states = vec![rope.to_string()];
    for transaction in &edits {
        let version = paged.apply(transaction).unwrap().unwrap();
        rope.apply(transaction.clone()).unwrap();
        assert_eq!(version, paged.revision().version());
        assert_agrees(&paged, &rope.to_string());
        states.push(rope.to_string());
    }
    assert!(paged.is_modified());
    for state in states.iter().rev().skip(1) {
        assert_eq!(paged.undo(), rope.undo());
        assert_eq!(&paged.text().unwrap(), state);
    }
    assert_eq!(paged.undo(), None);
    assert!(!paged.is_modified());
    for state in states.iter().skip(1) {
        assert_eq!(paged.redo(), rope.redo());
        assert_eq!(&paged.text().unwrap(), state);
    }
    assert_eq!(paged.redo(), None);
}

#[test]
fn one_transaction_of_several_changes_is_one_undo_step() {
    let mut paged = loaded("one two three\n");
    let mut rope = TextBuffer::from_text("one two three\n", BufferBytesMax::default()).unwrap();
    let change = |start: usize, end: usize, text: &str| {
        let range = CharRange::new(
            CharPosition::from_validated(start),
            CharPosition::from_validated(end),
        )
        .unwrap();
        TextChange::replace(range, text)
    };
    let transaction = EditTransaction::new(
        CharPosition::from_validated(2),
        vec![change(0, 3, "1"), change(4, 7, "zwei"), change(13, 13, "!")],
    )
    .unwrap();
    paged.apply(&transaction).unwrap().unwrap();
    rope.apply(transaction).unwrap();
    assert_eq!(paged.text().unwrap(), "1 zwei three!\n");
    assert_eq!(paged.text().unwrap(), rope.to_string());
    assert_eq!(paged.undo(), rope.undo());
    assert_eq!(paged.text().unwrap(), "one two three\n");
    assert_eq!(paged.redo(), rope.redo());
}

#[test]
fn a_rejected_edit_changes_nothing() {
    let mut paged = loaded("one\ntwo\n");
    let revision = paged.revision();
    let rejected = [
        (edit(7, 8, ""), EditError::MissingFinalLineTerminator),
        (edit(0, 8, ""), EditError::MissingFinalLineTerminator),
        (edit(8, 8, "x"), EditError::MissingFinalLineTerminator),
        (
            edit(4, 9, ""),
            EditError::RangeOutOfBounds {
                start: 4,
                end: 9,
                len_chars: 8,
            },
        ),
    ];
    for (transaction, error) in rejected {
        assert_eq!(paged.apply(&transaction), Ok(Err(error.into())));
    }
    assert_eq!(paged.revision(), revision);
    assert_eq!(paged.undo(), None);
    // A delete that leaves an earlier line ending at the end is an edit.
    assert!(paged.apply(&edit(4, 8, "")).unwrap().is_ok());
    assert_eq!(paged.text().unwrap(), "one\n");
}

#[test]
fn a_read_of_a_page_that_is_not_resident_fails_and_an_edit_changes_nothing() {
    let text = text_with_split_pages();
    let pages = MemoryPages::new(text.as_bytes());
    let mut paged = PagedText::new(pages.index(), Arc::new(NoPages), LineEnding::Crlf);
    paged.finish_load();

    // The index alone answers the sizes and each position at a piece end.
    assert_eq!(paged.len_bytes(), text.len() + 2);
    assert_eq!(paged.line_count(), 5);
    assert_eq!(
        paged
            .char_to_byte(CharPosition::from_validated(0))
            .unwrap()
            .get(),
        0
    );
    let line = LineIndex::from_validated(1);
    assert_eq!(paged.line_text(line), Err(NotResident));
    assert_eq!(paged.line_start(line), Err(NotResident));
    assert_eq!(paged.text(), Err(NotResident));
    let revision = paged.revision();
    assert_eq!(paged.apply(&edit(3, 4, "x")), Err(NotResident));
    assert_eq!(paged.revision(), revision);
    assert!(!paged.is_modified());

    // A worker repeats the read on a snapshot whose source waits for a page.
    let snapshot = paged.snapshot(Arc::new(pages));
    assert_eq!(snapshot.line_text(line).as_deref(), Ok("second line"));
    assert_eq!(snapshot.revision(), revision);
}

#[test]
fn the_text_grows_with_the_index_and_an_older_undo_state_sees_the_growth() {
    let text = text_with_split_pages();
    let pages = MemoryPages::new(text.as_bytes());
    let summaries = pages.summaries();
    let mut index = PageIndex::new();
    index.extend(PageNumber::new(0), [summaries[0]]).unwrap();
    let mut paged = PagedText::new(index, Arc::new(pages), LineEnding::Crlf);

    // The first page ends inside a character, so the text ends in front of it.
    assert!(paged.is_loading());
    assert_eq!(paged.len_bytes(), PAGE_BYTES - 1);
    assert_eq!(paged.text().unwrap(), text[..PAGE_BYTES - 1]);
    assert_eq!(paged.line_count(), 3);

    let len = paged.len_chars();
    assert_eq!(
        paged.apply(&edit(len, len, "x")),
        Ok(Err(PagedEditError::LoadingEnd))
    );
    paged.apply(&edit(0, 5, "FIRST")).unwrap().unwrap();
    // This edit reaches into the tail, so the body takes the loaded part.
    paged.apply(&edit(len - 3, len - 1, "")).unwrap().unwrap();

    paged
        .extend_index(PageNumber::new(1), summaries[1..].iter().copied())
        .unwrap();
    paged.finish_load();
    let mut expected = format!("FIRST{}\r\n", &text[5..]);
    expected.replace_range(PAGE_BYTES - 4..PAGE_BYTES - 2, "");
    assert_eq!(paged.text().unwrap(), expected);
    assert_agrees(&paged, &expected);

    paged.undo();
    paged.undo();
    assert_agrees(&paged, &format!("{text}\r\n"));
    assert!(!paged.is_modified());
    paged.redo();
    assert_eq!(paged.text().unwrap(), format!("FIRST{}\r\n", &text[5..]));
}

#[test]
fn the_length_of_a_long_line_reads_the_pages_of_its_ends_only() {
    let text = format!("head\n{}\ntail\n", "\u{e9}".repeat(3 * PAGE_BYTES));
    let pages = MemoryPages::new(text.as_bytes());
    let source = Arc::new(Counting {
        pages: pages.clone(),
        reads: AtomicUsize::new(0),
    });
    let mut paged = PagedText::new(pages.index(), Arc::clone(&source) as _, LineEnding::Lf);
    paged.finish_load();
    let line = LineIndex::from_validated(1);
    assert_eq!(paged.line_len_chars(line), Ok(3 * PAGE_BYTES));
    assert!(source.reads.load(Ordering::Relaxed) <= 3);
    assert_eq!(pages.index().page_count(), 7);
}

#[test]
fn the_history_keeps_the_newest_steps_and_forgets_an_unreachable_saved_state() {
    let mut paged = loaded("\n");
    for _ in 0..UNDO_HISTORY_ENTRIES_MAX + 5 {
        paged.apply(&edit(0, 0, "x")).unwrap().unwrap();
    }
    let mut undone = 0;
    while paged.undo().is_some() {
        undone += 1;
    }
    assert_eq!(undone, UNDO_HISTORY_ENTRIES_MAX);
    assert_eq!(paged.len_chars(), 6);
    assert!(paged.is_modified());
    paged.mark_saved();
    paged.apply(&edit(0, 0, "y")).unwrap().unwrap();
    assert!(paged.is_modified());
    paged.undo();
    assert!(!paged.is_modified());
}
