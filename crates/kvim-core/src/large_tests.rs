use std::sync::Arc;

use super::*;
use crate::{CharRange, LineEnding, MemoryPages, PAGE_BYTES, PageNumber, TextChange};

/// Returns a rope buffer and a large buffer over the same text.
fn pair(text: &str) -> (TextBuffer, TextBuffer) {
    let pages = MemoryPages::new(text.as_bytes());
    let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::detect(text));
    paged.finish_load();
    (TextBuffer::from_text(text), TextBuffer::paged(paged))
}

fn replace(buffer: &TextBuffer, start: usize, end: usize, text: &str) -> EditTransaction {
    let at = |position| buffer.char_position(position).expect("the position exists");
    let range = CharRange::new(at(start), at(end)).expect("the range ascends");
    EditTransaction::single(at(start), TextChange::replace(range, text))
}

/// Compares what both storages report of their present state.
fn assert_same(rope: &TextBuffer, large: &TextBuffer) {
    assert_eq!(rope.text(), large.text());
    assert_eq!(rope.len_chars(), large.len_chars());
    assert_eq!(rope.len_bytes(), large.len_bytes());
    assert_eq!(rope.line_count(), large.line_count());
    assert_eq!(rope.file_content(), large.file_content());
    assert_eq!(rope.logical_len_bytes(), large.logical_len_bytes());
    assert_eq!(rope.is_modified(), large.is_modified());
    assert_eq!(rope.line_splices(), large.line_splices());
    assert_eq!(rope.text_splices(), large.text_splices());
    assert_eq!(rope.history_move(), large.history_move());
    for line in 0..rope.line_count() {
        let line = rope.line_index(line).expect("the line exists");
        assert_eq!(rope.line_text(line), large.line_text(line));
        assert_eq!(rope.line_start(line), large.line_start(line));
        assert_eq!(rope.line_is_ascii(line), large.line_is_ascii(line));
    }
}

#[test]
fn a_large_buffer_reads_as_the_rope_reads() {
    let (rope, large) = pair("one\r\ntw\u{f6}\n\nlast\n");
    assert!(large.is_large() && !rope.is_large());
    assert_same(&rope, &large);
    for position in 0..=rope.len_chars() {
        let position = rope.char_position(position).expect("the position exists");
        assert_eq!(rope.char_to_line(position), large.char_to_line(position));
        assert_eq!(rope.char_to_byte(position), large.char_to_byte(position));
        assert_eq!(
            rope.char_to_column(position),
            large.char_to_column(position)
        );
    }
    assert_eq!(large.to_string(), rope.to_string());
    assert_eq!(large.snapshot().text(), rope.text());
    assert!(large.lone_carriage_returns().is_empty());
}

#[test]
fn edits_undo_and_redo_report_the_same_splices() {
    let (mut rope, mut large) = pair("one\ntwo\nthree\nfour\n");
    let edits: [(usize, usize, &str); 7] = [
        (4, 8, ""),             // a whole line leaves
        (4, 4, "new\nlines\n"), // whole lines arrive
        (1, 2, "X\nY"),         // a break inside a line
        (0, 0, "a"),            // no line changes
        (2, 9, ""),             // a range over breaks
        (3, 3, "\n"),
        (0, 5, "z\n"),
    ];
    for (start, end, text) in edits {
        let transaction = replace(&rope, start, end, text);
        assert_eq!(
            rope.apply(transaction.clone()).is_ok(),
            large.apply(transaction).is_ok()
        );
        assert_same(&rope, &large);
    }
    for _ in 0..edits.len() {
        assert_eq!(rope.undo(), large.undo());
        assert_same(&rope, &large);
    }
    assert_eq!(large.undo(), None);
    assert!(!large.is_modified());
    for _ in 0..3 {
        assert_eq!(rope.redo(), large.redo());
        assert_same(&rope, &large);
    }
}

#[test]
fn seeded_edits_keep_both_storages_equal() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |bound: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % bound.max(1)
    };
    let texts = [
        "",
        "x",
        "\n",
        "ab\ncd\n",
        "long \u{e9} text",
        "\r\n",
        "q\n\n",
    ];
    let (mut rope, mut large) = pair("alpha\nbeta\ngamma\ndelta\n");
    let (mut rope_step, mut large_step) = (None, None);
    for round in 0..600 {
        match next(10) {
            0 => assert_eq!(rope.undo(), large.undo()),
            1 => assert_eq!(rope.redo(), large.redo()),
            kind => {
                // The final line ending stays, so every edit is valid.
                let len = rope.len_chars() - 1;
                let start = next(len + 1);
                let end = (start + next(6)).min(len);
                let transaction = replace(&rope, start, end, texts[next(texts.len())]);
                if kind < 5 {
                    rope_step = rope.apply_step(transaction.clone(), rope_step).ok();
                    large_step = large.apply_step(transaction, large_step).ok();
                    assert_eq!(rope_step.is_some(), large_step.is_some());
                } else {
                    assert_eq!(
                        rope.apply(transaction.clone()).is_ok(),
                        large.apply(transaction).is_ok()
                    );
                }
            }
        }
        assert_eq!(rope.text(), large.text(), "round {round}");
        assert_eq!(rope.text_splices(), large.text_splices(), "round {round}");
        assert_eq!(rope.line_splices(), large.line_splices(), "round {round}");
        assert_eq!(rope.history_move(), large.history_move(), "round {round}");
        assert_eq!(rope.is_modified(), large.is_modified(), "round {round}");
    }
}

#[test]
fn an_open_step_takes_further_changes_and_undoes_as_one() {
    let (mut rope, mut large) = pair("\n");
    let (mut rope_step, mut large_step) = (None, None);
    for (at, text) in [(0, "a"), (1, "b"), (2, "\nc")] {
        let transaction = replace(&rope, at, at, text);
        rope_step = Some(rope.apply_step(transaction.clone(), rope_step).unwrap());
        large_step = Some(large.apply_step(transaction, large_step).unwrap());
        assert_same(&rope, &large);
    }
    assert_eq!(rope.undo(), large.undo());
    assert_same(&rope, &large);
    assert_eq!(large.text().as_deref(), Ok("\n"));
    assert_eq!(rope.redo(), large.redo());
    assert_same(&rope, &large);
}

#[test]
fn a_draft_returns_its_changes_as_one_transaction() {
    let (mut rope, mut large) = pair("one\ntwo\nthree\n");
    let (mut rope_draft, mut large_draft) = (rope.draft(), large.draft());
    assert_eq!(large_draft.applied_transaction(), Ok(None));
    for (start, end, text) in [(0, 1, "O"), (8, 8, "x\n"), (1, 3, ""), (9, 10, "TT")] {
        let transaction = replace(&rope_draft, start, end, text);
        rope_draft.apply(transaction.clone()).unwrap();
        large_draft.apply(transaction).unwrap();
    }
    let combined = large_draft.applied_transaction().unwrap().unwrap();
    assert_eq!(rope_draft.applied_transaction(), Ok(Some(combined.clone())));
    rope.apply(combined.clone()).unwrap();
    large.apply(combined).unwrap();
    assert_eq!(large.text(), large_draft.text());
    assert_same(&rope, &large);
}

#[test]
fn a_delete_of_every_line_leaves_no_line_and_undo_restores_it() {
    let (mut rope, mut large) = pair("one\ntwo\n");
    let start = rope.char_position(0).unwrap();
    let range = CharRange::new(start, rope.char_position(7).unwrap()).unwrap();
    let transaction = EditTransaction::removing_every_line(start, range);
    rope.apply(transaction.clone()).unwrap();
    large.apply(transaction).unwrap();
    assert_same(&rope, &large);
    assert_eq!(large.file_content().as_deref(), Ok(""));
    assert_eq!(large.logical_len_bytes(), 0);
    assert!(large.paged_text().unwrap().pieces().is_empty());
    large.undo();
    rope.undo();
    assert_same(&rope, &large);
}

#[test]
fn a_rejected_edit_names_its_cause_and_changes_nothing() {
    let (rope, mut large) = pair("one\n");
    let before = large.revision();
    assert_eq!(
        large.apply(replace(&rope, 3, 4, "")),
        Err(EditError::MissingFinalLineTerminator)
    );
    assert_eq!(large.revision(), before);
}

#[test]
fn the_last_line_of_a_running_load_waits_for_the_load() {
    let text = "first\nsecond\npart";
    let pages = MemoryPages::new(text.as_bytes());
    let paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    let mut large = TextBuffer::paged(paged);
    assert_eq!(large.line_count(), 3);
    let line = |index| LineIndex::from_validated(index);
    assert_eq!(large.line_text(line(1)).as_deref(), Ok("second"));
    assert!(!large.reached_load_end());
    assert_eq!(large.line_text(line(2)), Err(NotResident));
    assert!(large.reached_load_end());
    // A copy starts without the mark, so its own run decides.
    let mut copy = large.clone();
    assert!(!copy.reached_load_end());
    let end = copy.len_chars();
    let rope = TextBuffer::from_text(text);
    assert_eq!(
        copy.apply(replace(&rope, end, end, "x\n")),
        Err(EditError::LoadingEnd)
    );
    assert!(copy.reached_load_end());
    // An edit in front of the end works while the load runs.
    assert!(copy.apply(replace(&rope, 0, 0, "x")).is_ok());

    large.paged_text_mut().unwrap().finish_load();
    assert_eq!(large.line_text(line(2)).as_deref(), Ok("part"));
}

/// A page source that holds one page of a text.
#[derive(Debug)]
struct OnePage(MemoryPages, u64);

impl PageSource for OnePage {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        if page.get() == self.1 {
            self.0.page(page)
        } else {
            Err(NotResident)
        }
    }
}

#[test]
fn a_far_read_and_a_far_edit_report_text_that_is_not_resident() {
    let text = "line\n".repeat(PAGE_BYTES);
    let pages = MemoryPages::new(text.as_bytes());
    let index = pages.index();
    let mut paged = PagedText::new(index, Arc::new(OnePage(pages.clone(), 0)), LineEnding::Lf);
    paged.finish_load();
    let mut large = TextBuffer::paged(paged);
    let near = large.line_index(3).unwrap();
    let far = large.line_index(large.line_count() - 2).unwrap();
    assert_eq!(large.line_text(near).as_deref(), Ok("line"));
    assert_eq!(large.line_text(far), Err(NotResident));
    assert!(!large.reached_load_end());
    assert!(!large.is_resident(0..1));

    let rope = TextBuffer::from_text(&text);
    let at = large.len_chars() - 3;
    assert_eq!(
        large.apply(replace(&rope, at, at, "x")),
        Err(EditError::NotResident)
    );
    // A worker reads each page, and the result keeps the undo history.
    let mut worker = large.with_page_source(Arc::new(pages));
    assert!(worker.apply(replace(&rope, at, at, "x")).is_ok());
    assert_eq!(worker.line_text(far).as_deref(), Ok("line"));
    assert!(worker.is_modified());
    worker.undo();
    assert!(!worker.is_modified());
}
