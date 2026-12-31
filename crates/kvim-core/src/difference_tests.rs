use super::*;
use crate::BufferBytesMax;

pub(crate) fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, BufferBytesMax::default()).expect("the test text is small")
}

fn hunk(old: (usize, usize), new: (usize, usize)) -> LineHunk {
    LineHunk {
        old: LineSpan::new(old.0, old.1),
        new: LineSpan::new(new.0, new.1),
    }
}

/// Applies the difference of two texts and returns the hunks.
fn applied(old: &str, new: &str) -> Vec<LineHunk> {
    let mut target = buffer(old);
    let file = buffer(new);
    let difference = line_difference(&target, &file);
    if let Some(transaction) = difference.transaction() {
        target
            .apply(transaction.clone())
            .expect("the transaction fits the buffer");
    }
    assert_eq!(
        target.file_content().unwrap(),
        file.file_content().unwrap(),
        "{old:?} -> {new:?}"
    );
    difference.hunks().to_vec()
}

#[test]
fn equal_texts_have_no_hunk_and_no_transaction() {
    let difference = line_difference(&buffer("a\nb\n"), &buffer("a\nb"));
    assert!(difference.hunks().is_empty());
    assert!(difference.transaction().is_none());
}

#[test]
fn hunks_name_added_changed_and_deleted_lines() {
    let hunks = applied("a\nb\nc\nd\ne\n", "x\na\nB\nc\ne\n");
    assert_eq!(
        hunks,
        [
            hunk((0, 0), (0, 1)),
            hunk((1, 2), (2, 3)),
            hunk((3, 4), (4, 4))
        ]
    );
    let kinds: Vec<_> = hunks.iter().map(|hunk| hunk.kind()).collect();
    assert_eq!(
        kinds,
        [HunkKind::Added, HunkKind::Changed, HunkKind::Deleted]
    );
}

#[test]
fn lines_compare_without_their_ending() {
    let hunks = applied("a\r\nb\nc\r\n", "a\nb\r\nc\r\n");
    assert!(hunks.is_empty());
    let difference = line_difference(&buffer("a\r\nb\n"), &buffer("a\nb\n"));
    assert!(difference.transaction().is_some());
}

#[test]
fn an_empty_text_and_a_text_turn_into_each_other() {
    assert_eq!(applied("", "a\nb\n"), [hunk((0, 0), (0, 2))]);
    assert_eq!(applied("a\r\nb\r\n", ""), [hunk((0, 2), (0, 0))]);
    assert_eq!(applied("", "\n"), [hunk((0, 0), (0, 1))]);
    assert_eq!(applied("\n", ""), [hunk((0, 1), (0, 0))]);
    assert!(applied("", "").is_empty());
}

#[test]
fn the_transaction_is_one_undo_step() {
    let mut target = buffer("one\ntwo\nthree\n");
    let file = buffer("zero\none\nthree\nfour\n");
    let transaction = line_difference(&target, &file)
        .transaction()
        .expect("the texts differ")
        .clone();
    target.apply(transaction).expect("the transaction fits");
    assert_eq!(
        target.undo(),
        Some(target.char_position(0).expect("exists"))
    );
    assert_eq!(target.file_content().unwrap(), "one\ntwo\nthree\n");
}

/// A fixed generator, so one seed replays one run.
pub(crate) struct SplitMix(pub(crate) u64);

impl SplitMix {
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^= value >> 31;
        usize::try_from(value % u64::try_from(bound).expect("small")).expect("small")
    }

    /// Returns a text of up to `lines_max` lines from a small alphabet.
    pub(crate) fn text(&mut self, lines_max: usize) -> String {
        const LINES: [&str; 6] = ["a", "b", "c", "", "a\r", "\u{e4}"];
        let mut text = String::new();
        for _ in 0..self.below(lines_max + 1) {
            text.push_str(LINES[self.below(LINES.len())]);
            text.push_str(if self.below(4) == 0 { "\r\n" } else { "\n" });
        }
        if self.below(5) == 0 && text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') && self.below(2) == 0 {
                text.pop();
            }
        }
        text
    }
}

#[test]
fn seeded_random_transactions_turn_the_old_text_into_the_new_text() {
    let mut random = SplitMix(0x6b76_696d);
    for _ in 0..2_000 {
        let old = random.text(8);
        let new = random.text(8);
        let hunks = applied(&old, &new);
        let mut old_end = 0;
        for hunk in &hunks {
            assert!(
                hunk.old.start >= old_end,
                "the hunks ascend: {old:?} -> {new:?}"
            );
            assert!(!(hunk.old.is_empty() && hunk.new.is_empty()));
            old_end = hunk.old.end;
        }
    }
}
