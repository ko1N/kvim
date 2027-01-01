use kvim_core::{CharRange, EditTransaction, TextChange};

use super::*;

fn append(text: &mut TextBuffer, inserted: &str) {
    let end = text.len_chars();
    let at = text.char_position(end).expect("the end exists");
    text.apply(EditTransaction::single(
        at,
        TextChange::insert(at, inserted),
    ))
    .expect("the insert fits");
}

fn replace_all(text: &mut TextBuffer, inserted: &str) {
    let start = text.char_position(0).expect("the start exists");
    let end = text
        .char_position(text.len_chars())
        .expect("the end exists");
    let range = CharRange::new(start, end).expect("the range ascends");
    text.apply(EditTransaction::single(
        start,
        TextChange::replace(range, inserted),
    ))
    .expect("the range fits");
}

fn content(text: &TextBuffer) -> String {
    text.file_content().expect("the buffer is resident")
}

fn round_trip(text: &TextBuffer) -> TextBuffer {
    let content = content(text);
    UndoRecord::decode(&UndoRecord::capture(text).encode(&content), &content)
        .expect("the record matches the content")
        .restore(&content)
        .expect("the walk reaches the file content")
}

#[test]
fn undo_after_a_restart_reaches_each_kept_step() {
    let mut text = TextBuffer::from_text("start\n");
    for index in 0..UNDO_HISTORY_ENTRIES_MAX + 5 {
        append(&mut text, &format!("line {index}\n"));
    }
    assert_eq!(UndoRecord::capture(&text).len(), UNDO_HISTORY_ENTRIES_MAX);

    let mut restored = round_trip(&text);
    assert!(!restored.is_modified());
    let mut steps = 0;
    loop {
        assert_eq!(restored.to_string(), text.to_string());
        let (left, right) = (restored.undo(), text.undo());
        if left.is_none() {
            break;
        }
        assert_eq!(left, right, "each step restores its cursor");
        steps += 1;
    }
    assert_eq!(steps, UNDO_HISTORY_ENTRIES_MAX);
}

#[test]
fn the_record_keeps_the_newest_steps_inside_the_text_bound() {
    let large = format!("{}\n", "x".repeat(STEPS_BYTES_MAX / 2));
    let mut text = TextBuffer::from_text("first\n");
    append(&mut text, &large);
    append(&mut text, &large);
    append(&mut text, "last\n");

    let record = UndoRecord::capture(&text);
    assert_eq!(record.len(), 2, "the older large step passes the bound");
    let encoded = record.encode(&content(&text));
    assert!(encoded.len() as u64 <= UNDO_FILE_READ_BYTES);

    let mut restored = round_trip(&text);
    assert!(restored.undo().is_some());
    assert!(restored.undo().is_some());
    assert!(restored.undo().is_none());
    assert_eq!(restored.to_string(), format!("first\n{large}"));
}

#[test]
fn a_replacement_of_the_whole_text_stores_both_texts() {
    let mut text = TextBuffer::from_text("old text\n");
    replace_all(&mut text, "new text\n");
    let mut restored = round_trip(&text);
    assert!(restored.undo().is_some());
    assert_eq!(restored.to_string(), "old text\n");
}

#[test]
fn a_file_of_the_old_version_is_ignored() {
    let mut text = TextBuffer::from_text("one\n");
    append(&mut text, "two\n");
    let content = content(&text);
    let mut encoded = UndoRecord::capture(&text).encode(&content);
    encoded[8..12].copy_from_slice(&1_u32.to_le_bytes());
    assert!(UndoRecord::decode(&encoded, &content).is_none());
}

#[test]
fn a_failed_step_checksum_is_ignored() {
    let mut text = TextBuffer::from_text("one\n");
    append(&mut text, "two\n");
    let content = content(&text);
    let mut encoded = UndoRecord::capture(&text).encode(&content);
    // The last byte of the last inserted text precedes its checksum.
    let inserted = encoded.len() - 9;
    encoded[inserted] ^= 1;
    assert!(UndoRecord::decode(&encoded, &content).is_none());
}

#[test]
fn a_file_above_the_read_bound_is_ignored() {
    let mut text = TextBuffer::from_text("one\n");
    append(&mut text, "two\n");
    let content = content(&text);
    let mut encoded = UndoRecord::capture(&text).encode(&content);
    encoded.resize(
        usize::try_from(UNDO_FILE_READ_BYTES).expect("the bound fits") + 1,
        0,
    );
    assert!(UndoRecord::decode(&encoded, &content).is_none());
}

#[test]
fn unknown_line_flags_are_ignored() {
    let mut text = TextBuffer::from_text("one\n");
    append(&mut text, "two\n");
    let content = content(&text);
    let mut encoded = UndoRecord::capture(&text).encode(&content);
    encoded[HEADER_BYTES + 8] |= 4;
    assert!(UndoRecord::decode(&encoded, &content).is_none());
}
