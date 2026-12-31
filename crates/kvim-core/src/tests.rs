//! Behavior tests for the buffer, its coordinates, and its bounded history.

use super::{
    BufferBytesMax, CharRange, CoordinateError, EditError, EditTransaction, LineEnding, LineSplice,
    LoadError, TextBuffer, TextChange, TextSplice, UNDO_HISTORY_ENTRIES_MAX,
};

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, BufferBytesMax::default()).expect("the test text is small")
}

fn range(buffer: &TextBuffer, start: usize, end: usize) -> CharRange {
    let start = buffer.char_position(start).expect("the start exists");
    let end = buffer.char_position(end).expect("the end exists");
    CharRange::new(start, end).expect("the test range ascends")
}

fn replace(buffer: &mut TextBuffer, start: usize, end: usize, text: &str) {
    let cursor = buffer.char_position(start).expect("the cursor exists");
    let change = TextChange::replace(range(buffer, start, end), text);
    buffer
        .apply(EditTransaction::single(cursor, change))
        .expect("the test range fits the buffer");
}

#[test]
fn an_edit_sequence_produces_deterministic_text() {
    let mut buffer = buffer("let value = 1;\n");
    replace(&mut buffer, 12, 13, "42");
    replace(&mut buffer, 0, 0, "// note\n");
    replace(&mut buffer, 8, 12, "");
    assert_eq!(buffer.to_string(), "// note\nvalue = 42;\n");
    assert_eq!(buffer.version().get(), 3);
}

#[test]
fn replacement_resets_restored_history_version_and_preserves_undo() {
    let mut current = buffer("original");
    replace(&mut current, 0, 0, "stale ");

    let mut replacement = buffer("loaded");
    replace(&mut replacement, 6, 6, " text");
    assert_eq!(replacement.version().get(), 1);
    assert_eq!(replacement.to_string(), "loaded text\n");

    current.advance_replacement(replacement);

    assert_eq!(current.revision().generation().get(), 1);
    assert_eq!(current.version().get(), 0);
    assert_eq!(current.to_string(), "loaded text\n");
    assert!(current.undo().is_some());
    assert_eq!(current.to_string(), "loaded\n");
}

#[test]
fn one_transaction_changes_several_lines_and_reverses_as_one_step() {
    let mut buffer = buffer("one\ntwo\nthree\n");
    let cursor = buffer.char_position(0).expect("the cursor exists");
    let changes = vec![
        TextChange::insert(buffer.char_position(0).expect("the position exists"), "> "),
        TextChange::delete(range(&buffer, 4, 7)),
        TextChange::replace(range(&buffer, 8, 13), "3"),
    ];
    let transaction = EditTransaction::new(cursor, changes).expect("the changes ascend");
    buffer
        .apply(transaction)
        .expect("the ranges fit the buffer");
    assert_eq!(buffer.to_string(), "> one\n\n3\n");

    assert_eq!(buffer.undo(), Some(cursor));
    assert_eq!(buffer.to_string(), "one\ntwo\nthree\n");
}

#[test]
fn a_rejected_transaction_leaves_the_buffer_unchanged() {
    let mut buffer = buffer("abc");
    let short = buffer.char_position(3).expect("the position exists");
    let long = TextBuffer::from_text("abcdefgh", BufferBytesMax::default())
        .expect("the text is small")
        .char_position(8)
        .expect("the position exists");
    let change = TextChange::delete(CharRange::new(short, long).expect("the range ascends"));

    assert_eq!(
        buffer.apply(EditTransaction::single(short, change)),
        Err(EditError::RangeOutOfBounds {
            start: 3,
            end: 8,
            len_chars: 4,
        })
    );
    assert_eq!(
        buffer.apply(EditTransaction::single(
            long,
            TextChange::insert(short, "x")
        )),
        Err(EditError::CursorOutOfBounds {
            position: 8,
            len_chars: 4,
        })
    );
    assert_eq!(buffer.to_string(), "abc\n");
    assert_eq!(buffer.version().get(), 0);
    assert!(!buffer.is_modified());
}

#[test]
fn a_byte_offset_inside_a_character_is_a_typed_error() {
    // The buffer terminates the last line of the text, so it holds one line
    // feed behind the three characters.
    let buffer = buffer("aé漢");
    assert_eq!(buffer.len_bytes(), 7);
    assert_eq!(buffer.len_chars(), 4);

    for boundary in [0, 1, 3, 6, 7] {
        assert!(buffer.byte_offset(boundary).unwrap().is_ok());
    }
    for split in [2, 4, 5] {
        assert_eq!(
            buffer.byte_offset(split).unwrap(),
            Err(CoordinateError::ByteSplitsCharacter { offset: split })
        );
    }
    assert_eq!(
        buffer.byte_offset(8).unwrap(),
        Err(CoordinateError::ByteOutOfBounds {
            offset: 8,
            len_bytes: 7,
        })
    );
}

#[test]
fn a_combining_mark_keeps_its_own_character_position() {
    // The text holds one base character and one combining acute accent.
    let mut buffer = buffer("e\u{301}x");
    assert_eq!(buffer.len_chars(), 4);
    assert_eq!(buffer.len_bytes(), 5);

    assert!(buffer.byte_offset(1).is_ok());
    assert_eq!(
        buffer.byte_offset(2).unwrap(),
        Err(CoordinateError::ByteSplitsCharacter { offset: 2 })
    );

    // An edit between the base character and the mark keeps valid text.
    replace(&mut buffer, 1, 1, "\u{302}");
    assert_eq!(buffer.to_string(), "e\u{302}\u{301}x\n");
    assert_eq!(buffer.undo().map(|cursor| cursor.get()), Some(1));
    assert_eq!(buffer.to_string(), "e\u{301}x\n");
}

#[test]
fn every_coordinate_kind_rejects_its_invalid_value() {
    let buffer = buffer("one\ntwo\n");
    assert_eq!(
        buffer.char_position(9),
        Err(CoordinateError::CharOutOfBounds {
            position: 9,
            len_chars: 8,
        })
    );
    assert_eq!(
        buffer.line_index(2),
        Err(CoordinateError::LineOutOfBounds {
            index: 2,
            line_count: 2,
        })
    );
    let line = buffer.line_index(0).expect("the first line exists");
    assert_eq!(
        buffer.source_column(line, 4).unwrap(),
        Err(CoordinateError::ColumnOutOfBounds {
            column: 4,
            line_len_chars: 3,
        })
    );
    assert!(buffer.source_column(line, 3).unwrap().is_ok());
}

#[test]
fn coordinates_convert_across_a_multi_byte_line() {
    let buffer = buffer("héllo\nwörld\n");
    let line = buffer.line_index(1).expect("the second line exists");
    let start = buffer.line_start(line).unwrap();
    assert_eq!(start.get(), 6);
    assert_eq!(buffer.char_to_byte(start).unwrap().get(), 7);

    let column = buffer
        .source_column(line, 3)
        .unwrap()
        .expect("the column exists");
    let position = buffer.column_to_char(line, column).unwrap();
    assert_eq!(position.get(), 9);
    assert_eq!(buffer.char_to_line(position).unwrap(), line);
    assert_eq!(buffer.char_to_column(position).unwrap(), column);

    let offset = buffer
        .byte_offset(11)
        .unwrap()
        .expect("the offset is a boundary");
    assert_eq!(buffer.byte_to_char(offset).unwrap().get(), 9);
}

#[test]
fn a_final_line_ending_terminates_the_last_line_instead_of_opening_one() {
    // The reference editor shows one line for `"one\n"`. The rope counts the
    // empty text behind the terminator as one more line, and the buffer does
    // not, so both editors show the same last line.
    let counts = [
        ("one\ntwo\n", 2),
        ("one\ntwo", 2),
        ("one\r\ntwo\r\n", 2),
        ("one\n", 1),
        ("one", 1),
        ("one\n\n", 2),
        ("\n", 1),
        ("", 1),
    ];
    for (text, lines) in counts {
        let buffer = buffer(text);
        assert_eq!(buffer.line_count(), lines, "{text:?}");
        assert!(buffer.line_index(lines - 1).is_ok(), "{text:?}");
        assert!(buffer.line_index(lines).is_err(), "{text:?}");
    }
}

#[test]
fn only_a_line_feed_ends_a_line() {
    // Every other break of Unicode is text inside its line.
    for inner in ["\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}"] {
        let text = format!("a{inner}b\r\nc{inner}d\n");
        let buffer = buffer(&text);
        assert_eq!(buffer.line_count(), 2, "{inner:?}");
        let line = |index| buffer.line_index(index).expect("the line exists");
        assert_eq!(buffer.line_text(line(0)).unwrap(), format!("a{inner}b"));
        assert_eq!(buffer.line_text(line(1)).unwrap(), format!("c{inner}d"));
        assert_eq!(buffer.file_content().unwrap(), text);
    }
}

#[test]
fn a_save_keeps_each_line_ending_and_ends_the_last_line() {
    let cases = [
        ("", ""),
        ("\n", "\n"),
        ("a", "a\n"),
        ("a\n", "a\n"),
        ("a\r\nb", "a\r\nb\r\n"),
        ("a\r\nb\nc\r\n", "a\r\nb\nc\r\n"),
        // The first line decides the ending that the load adds.
        ("a\nb\r\nc", "a\nb\r\nc\n"),
    ];
    for (loaded, saved) in cases {
        let buffer = buffer(loaded);
        assert_eq!(buffer.file_content().unwrap(), saved, "{loaded:?}");
        assert!(!buffer.is_modified(), "{loaded:?}");
    }
}

#[test]
fn a_buffer_without_a_line_differs_from_one_empty_line_through_undo_and_redo() {
    let mut buffer = buffer("one\n");
    let start = buffer.char_position(0).expect("the position exists");
    let content = range(&buffer, 0, 3);
    buffer
        .apply(EditTransaction::removing_every_line(start, content))
        .expect("the range keeps the terminator");
    assert_eq!(buffer.line_count(), 1);
    assert_eq!(buffer.file_content().unwrap(), "");

    replace(&mut buffer, 0, 0, "x");
    replace(&mut buffer, 0, 1, "");
    // The line that held a character stays a line.
    assert_eq!(buffer.file_content().unwrap(), "\n");

    buffer.undo();
    buffer.undo();
    assert_eq!(buffer.file_content().unwrap(), "");
    buffer.undo();
    assert_eq!(buffer.file_content().unwrap(), "one\n");
    buffer.redo();
    assert_eq!(buffer.file_content().unwrap(), "");
}

#[test]
fn a_carriage_return_is_lone_only_without_a_line_feed() {
    let mut buffer = buffer("\u{e9}\r\r\nb\r");
    let found = |buffer: &TextBuffer| {
        buffer
            .lone_carriage_returns()
            .iter()
            .map(|position| position.get())
            .collect::<Vec<_>>()
    };
    // The last one precedes the terminator that the load added.
    assert_eq!(found(&buffer), [1, 5]);
    replace(&mut buffer, 0, 1, "\r");
    assert_eq!(found(&buffer), [0, 1, 5]);

    // The text is longer than one chunk of the rope.
    let lines = 2_000;
    let long = self::buffer(&format!("{}a\rb\r\n", "x\r\n".repeat(lines)));
    assert_eq!(found(&long), [3 * lines + 1]);
}

/// Reads the lone carriage returns from the complete text.
fn lone_carriage_returns_by_scan(buffer: &TextBuffer) -> Vec<usize> {
    let text: Vec<char> = buffer.to_string().chars().collect();
    (0..text.len())
        .filter(|&at| text[at] == '\r' && text.get(at + 1) != Some(&'\n'))
        .collect()
}

#[test]
fn the_lone_carriage_returns_follow_each_edit_undo_and_redo() {
    let mut buffer = buffer("a\rb\r\nc\r\r\nd\n\r\re");
    let held = |buffer: &TextBuffer| {
        buffer
            .lone_carriage_returns()
            .iter()
            .map(|position| position.get())
            .collect::<Vec<_>>()
    };
    assert_eq!(held(&buffer), lone_carriage_returns_by_scan(&buffer));

    // A fixed generator, so each run makes the same edits.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % bound as u64).expect("the bound fits")
    };
    let pieces = [
        "", "\r", "\n", "\r\n", "x", "\r\r", "\n\r", "x\ry", "\u{e9}\r",
    ];
    for round in 0..600 {
        match next(8) {
            0 => {
                buffer.undo();
            }
            1 => {
                buffer.redo();
            }
            _ => {
                // The final terminator stays, so a range ends in front of it.
                let limit = buffer.to_string().chars().count() - 1;
                let mut bounds = [
                    next(limit + 1),
                    next(limit + 1),
                    next(limit + 1),
                    next(limit + 1),
                ];
                bounds.sort_unstable();
                let cursor = buffer.char_position(bounds[0]).expect("the cursor exists");
                let first = TextChange::replace(
                    range(&buffer, bounds[0], bounds[1].min(bounds[0] + 3)),
                    pieces[next(pieces.len())],
                );
                let mut changes = vec![first];
                // Two changes in one transaction, which can touch each other.
                if bounds[2] >= bounds[1].min(bounds[0] + 3) && next(2) == 0 {
                    changes.push(TextChange::replace(
                        range(&buffer, bounds[2], bounds[3].min(bounds[2] + 3)),
                        pieces[next(pieces.len())],
                    ));
                }
                let transaction =
                    EditTransaction::new(cursor, changes).expect("the changes ascend");
                buffer
                    .apply(transaction)
                    .expect("the ranges fit the buffer");
            }
        }
        assert_eq!(
            held(&buffer),
            lone_carriage_returns_by_scan(&buffer),
            "round {round}: {:?}",
            buffer.to_string()
        );
    }
}

#[test]
fn both_line_endings_survive_load_and_line_access() {
    let unix = buffer("one\ntwo\n");
    assert_eq!(unix.line_ending(), LineEnding::Lf);
    assert_eq!(unix.line_count(), 2);
    assert_eq!(
        unix.line_text(unix.line_index(1).expect("the line exists"))
            .unwrap(),
        "two"
    );

    let windows = buffer("one\r\ntwo\r\n");
    assert_eq!(windows.line_ending(), LineEnding::Crlf);
    assert_eq!(windows.line_count(), 2);
    let line = windows.line_index(0).expect("the line exists");
    assert_eq!(windows.line_text(line).unwrap(), "one");
    assert_eq!(windows.line_len_chars(line).unwrap(), 3);
    assert_eq!(windows.to_string(), "one\r\ntwo\r\n");
}

#[test]
fn a_mixed_file_keeps_its_first_line_ending_for_new_lines() {
    let mut buffer = buffer("one\r\ntwo\n");
    assert_eq!(buffer.line_ending(), LineEnding::Crlf);
    let ending = buffer.line_ending().as_str().to_owned();
    let end = buffer.len_chars();
    replace(&mut buffer, end, end, &ending);
    assert_eq!(buffer.to_string(), "one\r\ntwo\n\r\n");
    assert_eq!(
        buffer
            .line_text(buffer.line_index(1).expect("the line exists"))
            .unwrap(),
        "two"
    );
}

#[test]
fn deleting_or_replacing_the_final_terminator_is_rejected_atomically() {
    let mut buffer = buffer("abc\n");
    buffer.mark_saved();
    let version = buffer.version();
    let cursor = buffer.char_position(3).expect("the cursor exists");
    let terminator = range(&buffer, 3, 4);

    for replacement in ["", "x"] {
        let transaction =
            EditTransaction::single(cursor, TextChange::replace(terminator, replacement));
        assert_eq!(
            buffer.apply(transaction),
            Err(EditError::MissingFinalLineTerminator)
        );
        assert_eq!(buffer.to_string(), "abc\n");
        assert_eq!(buffer.version(), version);
        assert!(!buffer.is_modified());
        assert_eq!(buffer.undo(), None);
    }
}

#[test]
fn edits_enforce_the_persistent_byte_limit_atomically() {
    let limit = BufferBytesMax::new(8).expect("the test limit is valid");
    let mut buffer = TextBuffer::from_text("abc\n", limit).expect("the text fits");
    let cursor = buffer.char_position(3).expect("the cursor exists");

    buffer
        .apply(EditTransaction::single(
            cursor,
            TextChange::insert(cursor, "é"),
        ))
        .expect("the exact byte limit is accepted");
    assert_eq!(buffer.len_bytes(), 6);
    let version = buffer.version();
    buffer.mark_saved();

    assert_eq!(
        buffer.apply(EditTransaction::single(
            cursor,
            TextChange::insert(cursor, "漢"),
        )),
        Err(EditError::TooLarge {
            bytes: 9,
            max_bytes: 8,
        })
    );
    assert_eq!(buffer.to_string(), "abcé\n");
    assert_eq!(buffer.version(), version);
    assert!(!buffer.is_modified());

    assert_eq!(buffer.undo(), Some(cursor));
    assert_eq!(buffer.to_string(), "abc\n");
    assert!(buffer.logical_len_bytes() <= buffer.bytes_max().get() as usize);
    assert!(buffer.redo().is_some());
    assert_eq!(buffer.to_string(), "abcé\n");
    assert!(buffer.logical_len_bytes() <= buffer.bytes_max().get() as usize);
}

#[test]
fn replacements_and_multiple_changes_use_the_complete_result_size() {
    let limit = BufferBytesMax::new(8).expect("the test limit is valid");
    let mut buffer = TextBuffer::from_text("abcdef\n", limit).expect("the text fits");
    let cursor = buffer.char_position(0).expect("the cursor exists");
    let changes = vec![
        TextChange::replace(range(&buffer, 0, 3), "é"),
        TextChange::replace(range(&buffer, 4, 6), "xyzq"),
    ];
    buffer
        .apply(EditTransaction::new(cursor, changes).expect("the changes ascend"))
        .expect("all removals and replacements produce exactly eight bytes");
    assert_eq!(buffer.to_string(), "édxyzq\n");
    assert_eq!(buffer.len_bytes(), 8);

    let before = buffer.snapshot();
    assert_eq!(before.bytes_max(), limit);
    let changes = vec![
        TextChange::insert(buffer.char_position(0).expect("the position exists"), "x"),
        TextChange::delete(range(&buffer, 2, 3)),
    ];
    buffer
        .apply(EditTransaction::new(cursor, changes).expect("the changes ascend"))
        .expect("one inserted byte and one removed byte preserve the limit");
    assert_eq!(buffer.len_bytes(), 8);
}

#[test]
fn undo_and_redo_walk_the_history_in_both_directions() {
    let mut buffer = buffer("");
    replace(&mut buffer, 0, 0, "one");
    replace(&mut buffer, 3, 3, " two");
    assert_eq!(buffer.to_string(), "one two\n");

    assert!(buffer.undo().is_some());
    assert_eq!(buffer.to_string(), "one\n");
    assert!(buffer.undo().is_some());
    assert_eq!(buffer.to_string(), "\n");
    assert_eq!(buffer.undo(), None);

    assert!(buffer.redo().is_some());
    assert_eq!(buffer.to_string(), "one\n");
    assert_eq!(buffer.redo().map(|cursor| cursor.get()), Some(7));
    assert_eq!(buffer.to_string(), "one two\n");
    assert_eq!(buffer.redo(), None);
}

#[test]
fn a_new_transaction_discards_the_redo_entries() {
    let mut buffer = buffer("");
    replace(&mut buffer, 0, 0, "one");
    replace(&mut buffer, 3, 3, " two");
    assert!(buffer.undo().is_some());

    replace(&mut buffer, 3, 3, " three");
    assert_eq!(buffer.to_string(), "one three\n");
    assert_eq!(buffer.redo(), None);
    assert!(buffer.undo().is_some());
    assert_eq!(buffer.to_string(), "one\n");
}

#[test]
fn the_dirty_state_follows_the_saved_history_position() {
    let mut buffer = buffer("one\n");
    assert!(!buffer.is_modified());

    replace(&mut buffer, 4, 4, "two\n");
    assert!(buffer.is_modified());

    buffer.mark_saved();
    assert!(!buffer.is_modified());

    assert!(buffer.undo().is_some());
    assert!(buffer.is_modified());
    assert!(buffer.redo().is_some());
    assert!(!buffer.is_modified());

    assert!(buffer.undo().is_some());
    replace(&mut buffer, 4, 4, "three\n");
    // The discarded redo entry held the saved state.
    assert!(buffer.is_modified());
    assert!(buffer.undo().is_some());
    assert!(buffer.is_modified());
}

#[test]
fn the_history_keeps_at_most_the_entry_bound() {
    let overflow = 10;
    let mut buffer = buffer("");
    for _ in 0..UNDO_HISTORY_ENTRIES_MAX + overflow {
        replace(&mut buffer, 0, 0, "a");
    }

    let mut undone = 0;
    while buffer.undo().is_some() {
        undone += 1;
    }
    assert_eq!(undone, UNDO_HISTORY_ENTRIES_MAX);
    // The buffer keeps the line ending that terminates its one line.
    assert_eq!(buffer.len_chars(), overflow + 1);
}

#[test]
fn the_history_keeps_every_step_whatever_the_bytes_of_its_text() {
    // Twenty replacements of 1 MiB hold 40 MiB of text, which a byte bound of
    // the history would have cut.
    let content_bytes = 1024 * 1024;
    let first = format!("{}\n", "a".repeat(content_bytes - 1));
    let second = "b".repeat(content_bytes - 1);

    let mut buffer = buffer(&first);
    for edit in 0..20 {
        let replacement = if edit % 2 == 0 {
            &second
        } else {
            &first[..content_bytes - 1]
        };
        replace(&mut buffer, 0, content_bytes - 1, replacement);
    }

    let mut undone = 0;
    while buffer.undo().is_some() {
        undone += 1;
    }
    assert_eq!(undone, 20);
}

#[test]
fn an_oversized_text_never_becomes_a_buffer() {
    let limit = BufferBytesMax::new(8).expect("the test limit is valid");
    // The bound counts the line ending that a save adds.
    let exact = TextBuffer::from_text("1234567", limit).expect("eight bytes fit");
    assert_eq!(exact.logical_len_bytes(), 8);

    assert_eq!(
        TextBuffer::from_text("12345678", limit).unwrap_err(),
        LoadError::TooLarge {
            bytes: 9,
            max_bytes: 8,
        }
    );
    assert!(TextBuffer::from_text("1234567\n", limit).is_ok());
}

#[test]
fn undo_restores_the_original_text_for_generated_edit_sequences() {
    const ORIGINAL: &str = "fn main() {\n    println!(\"héllo wörld\");\n}\n";
    const REPLACEMENTS: [&str; 4] = ["", "x", "é\n", "    "];

    for seed in 0..32u64 {
        let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize
        };

        let mut buffer = buffer(ORIGINAL);
        let mut applied = 0;
        for _ in 0..16 {
            let editable_end = buffer.len_chars() - 1;
            let start = next() % (editable_end + 1);
            let end = start + next() % (editable_end + 1 - start).min(6);
            replace(&mut buffer, start, end, REPLACEMENTS[next() % 4]);
            applied += 1;
        }
        let edited = buffer.to_string();

        for _ in 0..applied {
            assert!(buffer.undo().is_some(), "every applied step reverses");
        }
        assert_eq!(buffer.to_string(), ORIGINAL);
        assert!(!buffer.is_modified());

        for _ in 0..applied {
            assert!(buffer.redo().is_some(), "every reversed step replays");
        }
        assert_eq!(buffer.to_string(), edited);
    }
}

#[test]
fn line_splices_name_the_complete_lines_that_a_change_replaced() {
    let splice = |first, removed, inserted| LineSplice {
        first,
        removed,
        inserted,
    };
    // (name, text, start, end, replacement, expected splices)
    type Case<'a> = (&'a str, &'a str, usize, usize, &'a str, &'a [LineSplice]);
    let cases: [Case<'_>; 6] = [
        ("delete a line", "a\nb\nc\n", 2, 4, "", &[splice(1, 1, 0)]),
        (
            "open below an empty line",
            "a\n\nc\n",
            2,
            2,
            "\nx",
            &[splice(2, 0, 1)],
        ),
        (
            "delete the last line",
            "a\n\nc\n",
            2,
            4,
            "",
            &[splice(2, 1, 0)],
        ),
        ("join", "a\nb\n", 1, 2, " ", &[splice(1, 1, 0)]),
        ("type on one line", "a\nb\n", 1, 1, "x", &[]),
        ("replace all", "a\nb\n", 0, 4, "c\n", &[splice(0, 2, 1)]),
    ];
    for (name, text, start, end, replacement, expected) in cases {
        let mut text = buffer(text);
        replace(&mut text, start, end, replacement);
        assert_eq!(text.line_splices(), expected, "{name}");
    }
}

/// Returns the next value of a fixed sequence below `limit`.
fn drawn(state: &mut u64, limit: usize) -> usize {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    (*state >> 33) as usize % limit
}

/// One undo step of many transactions must reverse to the text in front of it,
/// replay to the text behind it, and apply to a copy as one transaction.
#[test]
fn joined_changes_form_one_exact_undo_step() {
    for seed in 0..500_u64 {
        let mut state = seed;
        let start = "alpha\nbeta\ngamma\n";
        let mut live = buffer(start);
        let mut draft = live.snapshot();
        let mut step = None;
        for _ in 0..12 {
            let len = live.len_chars();
            // The last character is the line terminator, which every buffer
            // keeps.
            let from = drawn(&mut state, len);
            let to = from + drawn(&mut state, (len - from).min(6));
            let text = ["", "x", "yz\n", "\u{e9}\u{e9}", "  "][drawn(&mut state, 5)];
            let transaction = EditTransaction::new(
                live.char_position(from).expect("the position exists"),
                vec![TextChange::replace(range(&live, from, to), text)],
            )
            .expect("one change is valid");
            step = Some(
                live.apply_step(transaction.clone(), step)
                    .expect("the change fits"),
            );
            draft.apply(transaction).expect("the change fits");
        }
        let end = live.to_string();
        assert_eq!(draft.to_string(), end, "seed {seed}");

        let mut composed = buffer(start);
        composed
            .apply(
                draft
                    .applied_transaction()
                    .expect("one change for each touched part")
                    .expect("the draft holds changes"),
            )
            .expect("the combined change fits");
        assert_eq!(composed.to_string(), end, "combined, seed {seed}");

        live.undo();
        assert_eq!(live.to_string(), start, "undo, seed {seed}");
        assert_eq!(live.undo(), None, "one step only, seed {seed}");
        live.redo();
        assert_eq!(live.to_string(), end, "redo, seed {seed}");
    }
}

#[test]
fn a_saved_state_inside_a_step_is_not_reachable_again() {
    let mut buffer = buffer("\n");
    let at = buffer.char_position(0).expect("the position exists");
    let typed = EditTransaction::single(at, TextChange::insert(at, "a"));
    let step = buffer.apply_step(typed, None).expect("the text fits");
    buffer.mark_saved();

    let taken_back = EditTransaction::single(at, TextChange::delete(range(&buffer, 0, 1)));
    buffer
        .apply_step(taken_back, Some(step))
        .expect("the range exists");
    assert!(buffer.is_modified(), "the file holds the `a`");
    buffer.undo();
    assert!(buffer.is_modified());
}

#[test]
fn each_change_names_the_ranges_that_it_replaced_in_both_texts() {
    let mut text = buffer("ab\ncd\n");
    let at = |text: &TextBuffer, position| text.char_position(position).expect("inside the text");
    // Both texts hold every position of the test.
    let whole = text.snapshot();
    let range = |start, end| range(&whole, start, end);
    let changes = vec![
        TextChange::insert(at(&text, 0), "> "),
        TextChange::replace(range(3, 5), "x"),
    ];
    let transaction = EditTransaction::new(at(&text, 0), changes).expect("the changes ascend");
    text.apply(transaction).expect("the edit fits");
    assert_eq!(text.to_string(), "> ab\nx\n");
    let forward = [
        TextSplice {
            removed: range(0, 0),
            inserted: range(0, 2),
        },
        TextSplice {
            removed: range(3, 5),
            inserted: range(5, 6),
        },
    ];
    assert_eq!(text.text_splices(), forward);

    text.undo();
    let back: Vec<TextSplice> = forward
        .iter()
        .map(|splice| TextSplice {
            removed: splice.inserted,
            inserted: splice.removed,
        })
        .collect();
    assert_eq!(text.text_splices(), back);
    text.redo();
    assert_eq!(text.text_splices(), forward);
    assert!(text.snapshot().text_splices().is_empty());
}

#[test]
fn the_history_names_each_text_state_and_returns_to_its_name() {
    let mut text = buffer("");
    assert_eq!(text.history_move(), None);
    replace(&mut text, 0, 0, "a");
    let first = text.history_move().expect("the text changed");
    assert_eq!((first.step, first.oldest), (first.left, first.left));
    assert!(first.reached > first.left);

    // Two transactions of one step lead from the state inside the step, and
    // both name the state below the step.
    let mut step = None;
    let mut joined = Vec::new();
    for position in [1, 2] {
        let at = text.char_position(position).expect("inside the text");
        let typed = EditTransaction::single(at, TextChange::insert(at, "b"));
        step = Some(text.apply_step(typed, step).expect("the text fits"));
        joined.push(text.history_move().expect("the text changed"));
    }
    assert_eq!(joined[0].left, first.reached);
    assert_eq!(joined[1].left, joined[0].reached);
    assert_eq!(joined[1].step, first.reached);
    assert!(joined[1].reached > joined[0].reached);

    // One undo crosses the complete step, and the redo returns above it.
    text.undo();
    let undone = text.history_move().expect("the text changed");
    assert_eq!(
        (undone.left, undone.reached, undone.step),
        (joined[1].reached, first.reached, first.reached)
    );
    text.redo();
    let redone = text.history_move().expect("the text changed");
    assert_eq!(
        (redone.left, redone.reached, redone.step),
        (first.reached, joined[1].reached, first.reached)
    );

    // A new transaction after an undo reaches a state that no earlier one had.
    text.undo();
    replace(&mut text, 0, 0, "c");
    let branched = text.history_move().expect("the text changed");
    assert_eq!(branched.left, first.reached);
    assert!(branched.reached > joined[1].reached);
    assert_eq!(branched.oldest, first.left);
}

#[test]
fn the_oldest_state_follows_the_steps_that_leave_the_history() {
    let mut text = buffer("");
    replace(&mut text, 0, 0, "a");
    let first = text.history_move().expect("the text changed");
    for _ in 0..UNDO_HISTORY_ENTRIES_MAX {
        replace(&mut text, 0, 0, "a");
    }
    let last = text.history_move().expect("the text changed");
    assert_eq!(last.oldest, first.reached);
}

#[test]
fn a_copy_of_a_buffer_shares_its_history_and_changes_alone() {
    let mut original = buffer("one\n");
    let insert = |buffer: &TextBuffer, text: &str| {
        let at = buffer.char_position(0).expect("the position exists");
        EditTransaction::single(at, TextChange::insert(at, text))
    };
    let step = original
        .apply_step(insert(&original, "a"), None)
        .expect("the position fits the buffer");

    // The copy joins the open step, which both histories share until then.
    let mut copy = original.clone();
    copy.apply_step(insert(&copy, "b"), Some(step))
        .expect("the position fits the buffer");
    assert_eq!(copy.to_string(), "baone\n");
    assert_eq!(original.to_string(), "aone\n");

    copy.undo();
    assert_eq!(copy.to_string(), "one\n");
    original.undo();
    assert_eq!(original.to_string(), "one\n");
    original.redo();
    assert_eq!(original.to_string(), "aone\n");
}
