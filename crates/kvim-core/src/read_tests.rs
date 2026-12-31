use super::*;
use crate::{BufferBytesMax, EditTransaction, NotResident, TextChange};

/// A text of `lines` lines of ten bytes each.
fn buffer(lines: usize) -> TextBuffer {
    let text: String = (0..lines).map(|line| format!("{line:09}\n")).collect();
    TextBuffer::from_text(&text, BufferBytesMax::default()).expect("the text is small")
}

/// The lines of one page of the test text.
const PAGE_LINES: usize = PAGE_BYTES / 10;

fn line(buffer: &TextBuffer, index: usize) -> LineIndex {
    buffer.line_index(index).expect("the line exists")
}

#[test]
fn a_new_buffer_reads_every_line() {
    let buffer = buffer(4 * PAGE_LINES);
    assert!(buffer.is_resident(0..buffer.line_count()));
    assert_eq!(
        buffer.line_len_chars(line(&buffer, 4 * PAGE_LINES - 1)),
        Ok(9)
    );
    assert!(buffer.text().is_ok());
}

#[test]
fn pins_hold_the_visible_lines_and_one_page_on_each_side() {
    let mut buffer = buffer(8 * PAGE_LINES);
    let first = 3 * PAGE_LINES;
    buffer.pin_lines(Some(first..first + 40));

    assert!(buffer.is_resident(first - PAGE_LINES..first + 40 + PAGE_LINES));
    assert!(!buffer.is_resident(first - PAGE_LINES - 2..first));
    assert!(!buffer.is_resident(first..first + 40 + PAGE_LINES + 2));
    assert_eq!(
        buffer.line_text(line(&buffer, first)).as_deref(),
        Ok(&*format!("{first:09}"))
    );
    assert_eq!(buffer.line_text(line(&buffer, 0)), Err(NotResident));
    assert_eq!(buffer.line_len_chars(line(&buffer, 0)), Err(NotResident));
    assert_eq!(buffer.line_is_ascii(line(&buffer, 0)), Err(NotResident));
    assert_eq!(buffer.source_column(line(&buffer, 0), 1), Err(NotResident));
    assert_eq!(buffer.text(), Err(NotResident));
    assert_eq!(buffer.file_content(), Err(NotResident));
}

#[test]
fn a_range_read_needs_each_of_its_lines() {
    let mut buffer = buffer(8 * PAGE_LINES);
    buffer.pin_lines(Some(0..10));
    let position = |at: usize| buffer.char_position(at).expect("the position exists");
    let range = |start: usize, end: usize| {
        CharRange::new(position(start), position(end)).expect("the range ascends")
    };

    assert_eq!(
        buffer.range_text(range(0, 10)).as_deref(),
        Ok("000000000\n")
    );
    let far = 6 * PAGE_BYTES;
    assert_eq!(buffer.range_text(range(far, far)).as_deref(), Ok(""));
    assert_eq!(buffer.range_text(range(far, far + 1)), Err(NotResident));
    assert_eq!(buffer.range_text(range(0, far)), Err(NotResident));
}

#[test]
fn the_rope_converts_a_far_position_without_text() {
    let mut buffer = buffer(8 * PAGE_LINES);
    buffer.pin_lines(Some(0..10));
    let last = line(&buffer, buffer.line_count() - 1);
    let start = buffer.line_start(last).expect("the rope holds its tree");
    assert_eq!(buffer.char_to_line(start), Ok(last));
    assert_eq!(
        buffer.char_to_byte(start).map(ByteOffset::get),
        Ok(start.get())
    );
}

#[test]
fn a_snapshot_reads_every_line_and_a_clone_keeps_the_pins() {
    let mut buffer = buffer(8 * PAGE_LINES);
    buffer.pin_lines(Some(0..10));
    let far = line(&buffer, buffer.line_count() - 1);

    assert_eq!(buffer.clone().line_text(far), Err(NotResident));
    assert_eq!(buffer.draft().line_text(far), Err(NotResident));
    let snapshot = buffer.snapshot();
    assert!(snapshot.line_text(far).is_ok());
    assert_eq!(snapshot.text().ok(), Some(buffer.to_string()));

    buffer.pin_all();
    assert!(buffer.line_text(far).is_ok());
}

#[test]
fn pins_beyond_the_text_clamp_to_it() {
    let mut buffer = buffer(10);
    buffer.pin_lines([5..500, 900..901]);
    assert!(buffer.is_resident(0..10));
    assert!(buffer.text().is_ok());
}

#[test]
fn the_lines_of_an_edit_stay_resident_through_undo_and_redo() {
    let mut buffer = buffer(8 * PAGE_LINES);
    buffer.pin_lines(Some(0..10));
    let pinned_end = (0..buffer.line_count())
        .find(|index| !buffer.is_resident(*index..index + 1))
        .expect("the far lines are not resident");

    // A paste of many lines at the last pinned line.
    let at = buffer
        .line_start(line(&buffer, pinned_end - 1))
        .expect("the rope holds its tree");
    let pasted = "new\n".repeat(50);
    buffer
        .apply(EditTransaction::single(at, TextChange::insert(at, &pasted)))
        .expect("the position fits the buffer");
    assert!(buffer.is_resident(0..pinned_end + 50));
    assert!(!buffer.is_resident(0..pinned_end + 51));
    assert_eq!(
        buffer.line_text(line(&buffer, pinned_end + 48)).as_deref(),
        Ok("new")
    );

    buffer.undo();
    assert!(buffer.is_resident(0..pinned_end));
    assert!(!buffer.is_resident(0..pinned_end + 1));
    buffer.redo();
    assert!(buffer.is_resident(0..pinned_end + 50));
}
