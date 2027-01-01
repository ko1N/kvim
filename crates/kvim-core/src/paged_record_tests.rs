use std::sync::Arc;

use super::*;
use crate::{LineEnding, MemoryPages, PAGE_BYTES};

fn loaded(text: &str) -> PagedText {
    let pages = MemoryPages::new(text.as_bytes());
    let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::detect(text));
    paged.finish_load();
    paged
}

fn replace(text: &mut PagedText, start: usize, end: usize, inserted: &str) {
    let at = CharPosition::from_validated(start);
    text.apply(&EditTransaction::single(
        at,
        TextChange::replace(range(start, end).unwrap(), inserted),
    ))
    .unwrap()
    .unwrap();
}

#[test]
fn recorded_steps_rebuild_the_history_over_the_saved_text() {
    let base = "a line of a large file\n".repeat(3 * PAGE_BYTES / 23);
    let mut text = loaded(&base);
    let mut states = vec![text.text().unwrap()];
    for (start, end, inserted) in [(70_000, 70_004, "é"), (3, 3, "new\n"), (0, 30, "")] {
        replace(&mut text, start, end, inserted);
        states.push(text.text().unwrap());
    }
    let steps = text.recorded_steps(usize::MAX).unwrap();
    assert_eq!(steps.len(), 3);

    let saved = loaded(states.last().unwrap());
    let mut restored = saved.with_recorded_history(&steps).unwrap().unwrap();
    assert!(!restored.is_modified());
    for expected in states.iter().rev().skip(1) {
        assert!(restored.undo().is_some());
        assert_eq!(&restored.text().unwrap(), expected);
    }
    assert!(restored.undo().is_none());
    for expected in states.iter().skip(1) {
        assert!(restored.redo().is_some());
        assert_eq!(&restored.text().unwrap(), expected);
    }
    assert!(!restored.is_modified());
}

#[test]
fn a_step_above_the_bound_stays_in_memory_with_the_steps_below_it() {
    let mut text = loaded("one\ntwo\n");
    replace(&mut text, 0, 0, &"x".repeat(100));
    replace(&mut text, 0, 1, "y");
    let steps = text.recorded_steps(10).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].changes[0].removed, "x");
    assert_eq!(steps[0].changes[0].inserted, "y");
}

#[test]
fn steps_of_another_text_rebuild_nothing() {
    let mut text = loaded("one\ntwo\n");
    replace(&mut text, 0, 3, "uno");
    let steps = text.recorded_steps(usize::MAX).unwrap();
    assert!(
        loaded("six\ntwo\n")
            .with_recorded_history(&steps)
            .unwrap()
            .is_none()
    );
}
