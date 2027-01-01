use std::sync::Arc;

use super::super::buffer::LineEnding;
use super::super::memory_pages::MemoryPages;
use super::super::paged::PagedText;
use super::super::transaction::{CharRange, EditTransaction, TextChange};

fn loaded(bytes: &[u8]) -> PagedText {
    let pages = MemoryPages::new(bytes);
    let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    text.finish_load();
    text
}

fn insert(text: &mut PagedText, at: usize, added: &str) {
    let at = text.char_position(at).expect("the position exists");
    text.apply(&EditTransaction::single(at, TextChange::insert(at, added)))
        .expect("the pages are resident")
        .expect("the edit fits the text");
}

/// Writes the pieces as a save does, and makes the text read the result.
fn save(text: &mut PagedText) -> u32 {
    let content = text.text().expect("the pages are resident");
    let saved = MemoryPages::new(content.as_bytes());
    text.replace_file(saved.index(), Arc::new(saved))
}

#[test]
fn undo_and_redo_cross_a_save() {
    let mut text = loaded(b"one\ntwo\n");
    insert(&mut text, 0, "zero\n");
    assert_eq!(save(&mut text), 1);
    assert!(!text.is_modified());
    insert(&mut text, 0, "start\n");
    assert_eq!(text.text().as_deref(), Ok("start\nzero\none\ntwo\n"));

    assert!(text.undo().is_some());
    assert_eq!(text.file_number(), 1);
    assert!(!text.is_modified());
    assert!(text.undo().is_some());
    assert_eq!(text.file_number(), 0);
    assert_eq!(text.text().as_deref(), Ok("one\ntwo\n"));
    assert!(text.is_modified());

    assert!(text.redo().is_some());
    assert_eq!(text.text().as_deref(), Ok("zero\none\ntwo\n"));
    assert_eq!(text.file_number(), 1);
    assert_eq!(text.pieces().len(), 1);
    assert!(!text.is_modified());
    assert!(text.redo().is_some());
    assert_eq!(text.file_number(), 1);
    assert_eq!(text.text().as_deref(), Ok("start\nzero\none\ntwo\n"));
}

#[test]
fn an_edit_below_a_save_releases_the_newer_file() {
    let mut text = loaded(b"one\n");
    insert(&mut text, 0, "a\n");
    save(&mut text);
    assert_eq!(text.file_numbers().into_iter().collect::<Vec<_>>(), [0, 1]);
    assert!(text.undo().is_some());
    // The edit drops the redo step, which was the last state of file 1.
    insert(&mut text, 0, "b\n");
    assert_eq!(text.file_numbers().into_iter().collect::<Vec<_>>(), [0]);
    assert!(text.file_index(1).is_none());
    assert_eq!(text.text().as_deref(), Ok("b\none\n"));
    // The next save still takes a new number.
    assert_eq!(save(&mut text), 2);
}

#[test]
fn a_save_without_history_keeps_one_file() {
    let mut text = loaded(b"one\n");
    assert_eq!(save(&mut text), 1);
    assert_eq!(text.file_numbers().into_iter().collect::<Vec<_>>(), [1]);
    insert(&mut text, 0, "a\n");
    save(&mut text);
    text.forget_history();
    assert_eq!(text.file_numbers().into_iter().collect::<Vec<_>>(), [2]);
    assert!(text.undo().is_none());
    assert_eq!(text.text().as_deref(), Ok("a\none\n"));
}

#[test]
fn a_save_of_no_line_reads_an_empty_file() {
    let mut text = loaded(b"one\n");
    let start = text.char_position(0).expect("the position exists");
    let range = CharRange::new(start, text.char_position(3).expect("the end exists"))
        .expect("the range ascends");
    let delete = EditTransaction::removing_every_line(start, range);
    text.apply(&delete)
        .expect("the pages are resident")
        .expect("the edit fits the text");
    assert!(text.holds_no_line());
    assert!(text.pieces().is_empty());
    let saved = MemoryPages::new(b"");
    text.replace_file(saved.index(), Arc::new(saved));
    assert!(text.holds_no_line());
    assert_eq!(text.text().as_deref(), Ok("\n"));
    assert!(text.undo().is_some());
    assert_eq!(text.text().as_deref(), Ok("one\n"));
}

#[test]
fn a_change_behind_a_save_starts_a_new_step() {
    let mut text = loaded(b"one\n");
    let at = text.char_position(0).expect("the position exists");
    let first = EditTransaction::single(at, TextChange::insert(at, "a"));
    let open = text
        .apply_step(&first, None)
        .expect("the pages are resident")
        .expect("the edit fits the text");
    save(&mut text);
    let second = EditTransaction::single(at, TextChange::insert(at, "b"));
    text.apply_step(&second, Some(open))
        .expect("the pages are resident")
        .expect("the edit fits the text");
    assert!(text.undo().is_some());
    assert_eq!(text.text().as_deref(), Ok("aone\n"));
    assert_eq!(text.file_number(), 1);
}

#[test]
fn a_growth_continues_the_text_behind_an_edit_at_its_end() {
    let grown = MemoryPages::new(b"one\ntwo\nthree\n");
    let pages = MemoryPages::new(b"one\ntwo\n");
    let mut text = PagedText::new(pages.index(), Arc::new(grown.clone()), LineEnding::Lf);
    text.finish_load();
    insert(&mut text, 8, "mine\n");
    assert!(text.follows_growth());

    // The file grew: its last page is read again and continues the text.
    text.extend_index(crate::PageNumber::new(0), grown.summaries())
        .expect("the page continues the index");
    text.finish_load();
    assert_eq!(text.text().as_deref(), Ok("one\ntwo\nmine\nthree\n"));
    assert!(text.undo().is_some());
    assert_eq!(text.text().as_deref(), Ok("one\ntwo\nthree\n"));
}

#[test]
fn an_edit_behind_an_added_line_ending_does_not_follow_a_growth() {
    let mut text = loaded(b"one\ntwo");
    assert!(text.follows_growth());
    insert(&mut text, 8, "mine\n");
    assert_eq!(text.text().as_deref(), Ok("one\ntwo\nmine\n"));
    assert!(!text.follows_growth());
}
