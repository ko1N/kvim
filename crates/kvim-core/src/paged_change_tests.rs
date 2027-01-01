use std::sync::Arc;

use super::*;
use crate::{
    CharPosition, CharRange, EditTransaction, LineEnding, MemoryPages, PAGE_BYTES, TextChange,
};

fn loaded(text: &str) -> PagedText {
    let pages = MemoryPages::new(text.as_bytes());
    let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::detect(text));
    paged.finish_load();
    paged
}

fn replace(text: &mut PagedText, start: usize, end: usize, inserted: &str) {
    let at = CharPosition::from_validated(start);
    let range = CharRange::new(at, CharPosition::from_validated(end)).unwrap();
    text.apply(&EditTransaction::single(
        at,
        TextChange::replace(range, inserted),
    ))
    .unwrap()
    .unwrap();
}

/// Checks that the older text with its changed range replaced by the range of
/// the newer text gives the newer text.
fn assert_covers(older: &PagedText, newer: &PagedText) {
    let (old, new) = (older.text().unwrap(), newer.text().unwrap());
    let Some(range) = newer.changed_since(older) else {
        assert_eq!(old, new);
        return;
    };
    let chars = |text: &str, from: usize, count: usize| -> String {
        text.chars().skip(from).take(count).collect()
    };
    let rebuilt = chars(&old, 0, range.start)
        + &chars(&new, range.start, range.inserted_chars)
        + &chars(&old, range.start + range.removed_chars, usize::MAX);
    assert_eq!(rebuilt, new);
}

#[test]
fn equal_states_have_no_change() {
    let text = loaded("one\ntwo\n");
    assert_eq!(text.changed_since(&text.clone()), None);
}

#[test]
fn an_edit_in_a_large_text_gives_its_own_range() {
    let base = "line\n".repeat(3 * PAGE_BYTES / 5);
    let older = loaded(&base);
    let mut newer = older.clone();
    replace(&mut newer, 70_000, 70_004, "é");
    assert_eq!(
        newer.changed_since(&older),
        Some(ChangedRange {
            start: 70_000,
            removed_chars: 4,
            inserted_chars: 1,
        })
    );
    assert_covers(&older, &newer);
}

#[test]
fn an_undo_back_to_the_older_state_has_no_change() {
    let older = loaded("one\ntwo\n");
    let mut newer = older.clone();
    replace(&mut newer, 0, 3, "zero");
    newer.undo();
    assert_eq!(newer.changed_since(&older), None);
}

#[test]
fn random_edits_are_covered_by_the_changed_range() {
    let mut seed: u64 = 0x5eed_1234;
    let mut next = |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound.max(1) as u64) as usize
    };
    let base = "abcé\n".repeat(PAGE_BYTES / 2);
    let mut text = loaded(&base);
    for _ in 0..60 {
        let older = text.clone();
        for _ in 0..=next(3) {
            let len = text.len_chars() - 1;
            let start = next(len);
            let end = (start + next(40)).min(len);
            let inserted = ["", "x", "yé\n", "\n\n"][next(4)];
            replace(&mut text, start, end, inserted);
            if next(5) == 0 {
                text.undo();
            }
        }
        assert_covers(&older, &text);
    }
}
