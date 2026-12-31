//! Behavior tests for modes, cursors, motions, selections, search, and the viewport.

use std::num::{NonZeroU16, NonZeroU32};

use super::{
    ColumnLimit, CommandContext, CommandOutcome, Cursor, EditContext, EditingState, ModeState,
    Registers, SearchDirection, SearchError, SearchQuery, Selection, Viewport, ViewportAlignment,
    WindowState,
};
use crate::{Operator, PendingOperator};
use kvim_core::{CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_input::{Command, Mode};
use kvim_settings::{CaseSensitivity, DisplaySettings, EditorSettings, SearchSettings};

/// Five lines that cover a long line, an indented line, an empty line, a line of
/// blanks, and a last line without a terminator.
const SAMPLE: &str = "alpha beta\n    gamma\n\n   \nlast\n";

const MOTION_COMMANDS: &[Command] = &[
    Command::MoveLeft,
    Command::MoveRight,
    Command::MoveDown,
    Command::MoveUp,
    Command::MoveNextWordStart,
    Command::MovePreviousWordStart,
    Command::MoveNextWordEnd,
    Command::MoveFirstColumn,
    Command::MoveFirstNonBlank,
    Command::MoveLastNonBlank,
    Command::MoveLineEnd,
    Command::MoveFirstLine,
    Command::MoveLastLine,
    Command::MoveHalfPageDown,
    Command::MoveHalfPageUp,
    Command::MoveFullPageDown,
    Command::MoveFullPageUp,
    Command::CenterCursorLine,
    Command::AlignCursorLineTop,
    Command::AlignCursorLineBottom,
];

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, kvim_core::BufferBytesMax::default())
        .expect("the test text is small")
}

fn viewport(rows: u16, cells: u16) -> Viewport {
    Viewport::new(
        NonZeroU16::new(rows).expect("the test row count is not zero"),
        NonZeroU16::new(cells).expect("the test cell count is not zero"),
    )
}

fn window(rows: u16, cells: u16) -> WindowState {
    WindowState::new(viewport(rows, cells))
}

fn count(value: u32) -> Option<NonZeroU32> {
    Some(NonZeroU32::new(value).expect("the test count is not zero"))
}

#[test]
fn viewport_wheel_scrolls_within_buffer_bounds_and_keeps_scrolloff() {
    let buffer = buffer("one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n");
    let display = DisplaySettings {
        scrolloff_rows: 2,
        ..DisplaySettings::default()
    };

    let down = window(6, 80).scrolled_down(&buffer, 3, ColumnLimit::LastCharacter, &display);
    assert_eq!(down.unwrap().viewport().first_line(), 3);
    assert_eq!(down.unwrap().cursor().line().get(), 5);

    let bottom = down.unwrap().scrolled_down_to_last_page(
        &buffer,
        100,
        ColumnLimit::LastCharacter,
        &display,
    );
    assert_eq!(bottom.unwrap().viewport().first_line(), 4);
    assert_eq!(bottom.unwrap().cursor().line().get(), 6);

    let up = bottom
        .unwrap()
        .scrolled_up(&buffer, 2, ColumnLimit::LastCharacter, &display);
    assert_eq!(up.unwrap().viewport().first_line(), 2);
    assert_eq!(up.unwrap().cursor().line().get(), 5);

    let top = up
        .unwrap()
        .scrolled_up(&buffer, 100, ColumnLimit::LastCharacter, &display);
    assert_eq!(top.unwrap().viewport().first_line(), 0);
    assert_eq!(top.unwrap().cursor().line().get(), 3);

    let short = window(2, 80).scrolled_down(&buffer, 3, ColumnLimit::LastCharacter, &display);
    assert_eq!(short.unwrap().viewport().first_line(), 3);
    assert_eq!(short.unwrap().cursor().line().get(), 3);
}

fn apply(
    text: &mut TextBuffer,
    state: &mut EditingState,
    view: &mut WindowState,
    command: Command,
    repeat: Option<NonZeroU32>,
) -> CommandOutcome {
    let settings = EditorSettings::default();
    let mut registers = Registers::default();
    let mut context = EditContext {
        buffer: text,
        settings: &settings,
        search: None,
        language_indent_width: None,
        registers: &mut registers,
    };
    state
        .apply(&mut context, view, command, repeat)
        .unwrap()
        .outcome()
}

fn search(
    text: &mut TextBuffer,
    query: &SearchQuery,
    settings: &SearchSettings,
    state: &mut EditingState,
    view: &mut WindowState,
    command: Command,
) -> CommandOutcome {
    let settings = EditorSettings {
        search: *settings,
        ..EditorSettings::default()
    };
    let mut registers = Registers::default();
    let mut context = EditContext {
        buffer: text,
        settings: &settings,
        search: Some(query),
        language_indent_width: None,
        registers: &mut registers,
    };
    state
        .apply(&mut context, view, command, None)
        .unwrap()
        .outcome()
}

fn position(view: &WindowState) -> (usize, usize) {
    (view.cursor().line().get(), view.cursor().column().get())
}

#[test]
fn the_last_line_motion_stops_on_the_last_terminated_line() {
    // The final line ending terminates `beta`, so `G` reaches that line. An
    // empty line behind it would be a line that the file never held.
    let mut text = buffer("alpha\nbeta\n");
    let mut state = EditingState::new();
    let mut view = window(6, 20);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastLine,
        None,
    );
    assert_eq!(position(&view), (1, 0));
    assert_eq!(text.line_count(), 2);
}

#[test]
fn every_motion_stays_inside_an_empty_buffer() {
    let mut text = buffer("");
    for command in MOTION_COMMANDS {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        let outcome = apply(&mut text, &mut state, &mut view, *command, count(7));
        assert_eq!(outcome, CommandOutcome::Applied, "{command}");
        assert_eq!(position(&view), (0, 0), "{command}");
        assert_eq!(view.first_line(), 0, "{command}");
    }
}

#[test]
fn every_motion_from_the_buffer_start_reaches_its_position() {
    let expected: &[(Command, (usize, usize))] = &[
        (Command::MoveLeft, (0, 0)),
        (Command::MoveRight, (0, 1)),
        (Command::MoveDown, (1, 0)),
        (Command::MoveUp, (0, 0)),
        (Command::MoveNextWordStart, (0, 6)),
        (Command::MovePreviousWordStart, (0, 0)),
        (Command::MoveNextWordEnd, (0, 4)),
        (Command::MoveFirstColumn, (0, 0)),
        (Command::MoveFirstNonBlank, (0, 0)),
        (Command::MoveLineEnd, (0, 9)),
        (Command::MoveFirstLine, (0, 0)),
        (Command::MoveLastLine, (4, 0)),
        (Command::MoveHalfPageDown, (4, 0)),
        (Command::MoveHalfPageUp, (0, 0)),
        (Command::MoveFullPageDown, (4, 0)),
        (Command::MoveFullPageUp, (0, 0)),
        (Command::CenterCursorLine, (0, 0)),
        (Command::AlignCursorLineTop, (0, 0)),
        (Command::AlignCursorLineBottom, (0, 0)),
    ];

    let mut text = buffer(SAMPLE);
    for (command, place) in expected {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(&mut text, &mut state, &mut view, *command, None);
        assert_eq!(position(&view), *place, "{command}");
    }
}

#[test]
fn every_motion_from_the_buffer_end_stays_inside_the_buffer() {
    let expected: &[(Command, (usize, usize))] = &[
        (Command::MoveLeft, (4, 2)),
        (Command::MoveRight, (4, 3)),
        (Command::MoveDown, (4, 3)),
        (Command::MoveUp, (3, 2)),
        (Command::MoveNextWordStart, (4, 3)),
        (Command::MovePreviousWordStart, (4, 0)),
        (Command::MoveNextWordEnd, (4, 3)),
        (Command::MoveFirstColumn, (4, 0)),
        (Command::MoveFirstNonBlank, (4, 0)),
        (Command::MoveLineEnd, (4, 3)),
        (Command::MoveFirstLine, (0, 0)),
        (Command::MoveLastLine, (4, 0)),
        (Command::MoveHalfPageDown, (4, 3)),
        (Command::MoveHalfPageUp, (0, 3)),
        (Command::MoveFullPageDown, (4, 3)),
        (Command::MoveFullPageUp, (0, 3)),
        (Command::CenterCursorLine, (4, 3)),
        (Command::AlignCursorLineTop, (4, 3)),
        (Command::AlignCursorLineBottom, (4, 3)),
    ];

    let mut text = buffer(SAMPLE);
    for (command, place) in expected {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveLastLine,
            None,
        );
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveRight,
            count(3),
        );
        assert_eq!(
            position(&view),
            (4, 3),
            "the fixture starts at the last character"
        );

        apply(&mut text, &mut state, &mut view, *command, None);
        assert_eq!(position(&view), *place, "{command}");
    }
}

#[test]
fn a_count_past_a_buffer_limit_stops_at_the_limit() {
    let mut text = buffer(SAMPLE);
    let expected: &[(Command, (usize, usize))] = &[
        (Command::MoveDown, (4, 0)),
        (Command::MoveRight, (0, 9)),
        (Command::MoveNextWordStart, (4, 3)),
        (Command::MoveNextWordEnd, (4, 3)),
        (Command::MoveHalfPageDown, (4, 0)),
        (Command::MoveFullPageDown, (4, 0)),
        (Command::MoveLastLine, (4, 0)),
        (Command::MoveLineEnd, (4, 3)),
    ];
    for (command, place) in expected {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            *command,
            count(super::MOTION_COUNT_MAX as u32),
        );
        assert_eq!(position(&view), *place, "{command}");
    }

    // The same rule holds at the low limit.
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastLine,
        None,
    );
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveUp,
        count(super::MOTION_COUNT_MAX as u32),
    );
    assert_eq!(position(&view), (0, 0));
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLeft,
        count(super::MOTION_COUNT_MAX as u32),
    );
    assert_eq!(position(&view), (0, 0));
}

#[test]
fn a_count_before_a_line_motion_names_a_line_number() {
    let mut text = buffer(SAMPLE);
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastLine,
        count(2),
    );
    assert_eq!(
        position(&view),
        (1, 4),
        "the second line indents by four spaces"
    );

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveFirstLine,
        count(4),
    );
    assert_eq!(
        position(&view),
        (3, 2),
        "a line of blanks holds its last character"
    );

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveFirstLine,
        count(999),
    );
    assert_eq!(
        position(&view),
        (4, 0),
        "a line past the buffer stops at the last line"
    );
}

#[test]
fn motions_over_an_empty_line_and_a_line_of_blanks_stay_valid() {
    let mut text = buffer(SAMPLE);
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    // The empty line holds column zero only.
    apply(&mut text, &mut state, &mut view, Command::MoveLineEnd, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveDown,
        count(2),
    );
    assert_eq!(position(&view), (2, 0));

    // The line of blanks keeps the end-of-line preference.
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    assert_eq!(position(&view), (3, 2));

    // The first non-blank motion stays inside a line without a non-blank character.
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveFirstNonBlank,
        None,
    );
    assert_eq!(position(&view), (3, 2));

    // A word motion crosses the blank line and stops on the empty line. The
    // window owns the cursor, so the run starts from a fresh window.
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        count(3),
    );
    assert_eq!(position(&view), (2, 0), "an empty line is one word");
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        None,
    );
    assert_eq!(position(&view), (4, 0), "the blank line holds no word");
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MovePreviousWordStart,
        None,
    );
    assert_eq!(position(&view), (2, 0));
}

/// Four lines that separate the four line-end targets: an indented line that
/// ends with blanks, a Unicode line that ends with blanks, a line of blanks
/// alone, and a line without a blank.
const LINE_ENDS: &str = "  alpha  \n\tαβγ  δε  \n   \nplain";

#[test]
fn each_line_end_motion_reaches_its_own_column() {
    // The column of `0`, of `^` and `_`, of `g_`, and of `$` on each line.
    let expected: &[(usize, usize, usize, usize, usize)] = &[
        (0, 0, 2, 6, 8),
        (1, 0, 1, 7, 9),
        // A line of blanks holds no non-blank character: `^` keeps the last
        // column that Vim keeps, and `g_` keeps the first one.
        (2, 0, 2, 0, 2),
        (3, 0, 0, 4, 4),
    ];

    let mut text = buffer(LINE_ENDS);
    for &(line, first_column, first_non_blank, last_non_blank, line_end) in expected {
        let targets = [
            (Command::MoveFirstColumn, first_column),
            (Command::MoveFirstNonBlank, first_non_blank),
            (Command::MoveLastNonBlank, last_non_blank),
            (Command::MoveLineEnd, line_end),
        ];
        for (command, column) in targets {
            let mut state = EditingState::new();
            let mut view = window(10, 80);
            if line > 0 {
                apply(
                    &mut text,
                    &mut state,
                    &mut view,
                    Command::MoveDown,
                    count(line as u32),
                );
            }
            apply(&mut text, &mut state, &mut view, command, None);
            assert_eq!(position(&view), (line, column), "{command} on line {line}");
        }
    }
}

#[test]
fn a_count_before_the_last_non_blank_motion_names_a_later_line() {
    let mut text = buffer(LINE_ENDS);
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastNonBlank,
        count(4),
    );
    assert_eq!(position(&view), (3, 4));

    // A count past the last line stops at the last line.
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastNonBlank,
        count(super::MOTION_COUNT_MAX as u32),
    );
    assert_eq!(position(&view), (3, 4));
}

#[test]
fn a_horizontal_motion_passes_one_whole_grapheme_cluster() {
    // `e` and a combining acute are two characters and one cluster. Every step
    // below therefore lands on a cluster start, and never on the mark alone.
    let mut text = buffer("ae\u{301}b\n");
    let mut state = EditingState::new();
    let mut view = window(6, 20);

    apply(&mut text, &mut state, &mut view, Command::MoveRight, None);
    assert_eq!(position(&view), (0, 1));
    apply(&mut text, &mut state, &mut view, Command::MoveRight, None);
    assert_eq!(position(&view), (0, 3));
    apply(&mut text, &mut state, &mut view, Command::MoveLeft, None);
    assert_eq!(position(&view), (0, 1));

    // A count names clusters, so two steps reach the last cluster.
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveFirstColumn,
        None,
    );
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveRight,
        count(2),
    );
    assert_eq!(position(&view), (0, 3));

    // The line end holds a cluster start, not the mark of the last cluster.
    let mut marked = buffer("ae\u{301}\n");
    let mut state = EditingState::new();
    let mut view = window(6, 20);
    apply(
        &mut marked,
        &mut state,
        &mut view,
        Command::MoveLineEnd,
        None,
    );
    assert_eq!(position(&view), (0, 1));
}

/// Moves the cursor to one line and one column with plain motions.
fn place(
    text: &mut TextBuffer,
    state: &mut EditingState,
    view: &mut WindowState,
    line: usize,
    column: usize,
) {
    apply(text, state, view, Command::MoveFirstLine, None);
    if line > 0 {
        apply(text, state, view, Command::MoveDown, count(line as u32));
    }
    apply(text, state, view, Command::MoveFirstColumn, None);
    if column > 0 {
        apply(text, state, view, Command::MoveRight, count(column as u32));
    }
}

/// One `%` case: the buffer text, the start position, and the position that the
/// jump reaches, or `None` when the buffer holds no match for that start.
type BracketCase = (&'static str, (usize, usize), Option<(usize, usize)>);

#[test]
fn the_bracket_motion_reaches_the_partner_of_every_pair() {
    let expected: &[BracketCase] = &[
        // From the open bracket, and back from the close bracket.
        ("foo(bar)\n", (0, 3), Some((0, 7))),
        ("foo(bar)\n", (0, 7), Some((0, 3))),
        // From a position before the pair the line scan finds `(` first, so the
        // jump reaches the partner of that bracket, not the bracket itself.
        ("foo(bar)\n", (0, 0), Some((0, 7))),
        // A nested pair of the same delimiter never ends the walk.
        ("(a(b)c)\n", (0, 0), Some((0, 6))),
        ("(a(b)c)\n", (0, 2), Some((0, 4))),
        // Each delimiter of the table counts its own pair only.
        ("{a[b]c}\n", (0, 0), Some((0, 6))),
        ("{a[b]c}\n", (0, 2), Some((0, 4))),
        // The walk crosses lines.
        ("fn main() {\n    let x = 1;\n}\n", (0, 10), Some((2, 0))),
        ("fn main() {\n    let x = 1;\n}\n", (2, 0), Some((0, 10))),
        // A line without a bracket at or after the cursor reaches nothing.
        ("plain text\n", (0, 0), None),
        ("(a) tail\n", (0, 5), None),
        // An unmatched bracket reaches nothing.
        ("foo(bar\n", (0, 3), None),
        ("bar)\n", (0, 3), None),
        // The angle brackets stay out of the table, because `<` and `>` are
        // comparison operators.
        ("a<b>c\n", (0, 1), None),
        // A Unicode line counts characters, not bytes.
        ("αβ(γδ)ε\n", (0, 2), Some((0, 5))),
        ("αβ(γδ)ε\n", (0, 0), Some((0, 5))),
    ];

    for &(source, (line, column), target) in expected {
        let mut text = buffer(source);
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        place(&mut text, &mut state, &mut view, line, column);
        let outcome = apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveMatchingBracket,
            None,
        );
        match target {
            Some(reached) => {
                assert_eq!(outcome, CommandOutcome::Applied, "{source:?}");
                assert_eq!(position(&view), reached, "{source:?} from {line}:{column}");
            }
            None => {
                assert_eq!(outcome, CommandOutcome::SearchMissed, "{source:?}");
                assert_eq!(
                    position(&view),
                    (line, column),
                    "{source:?} keeps the cursor without a match"
                );
            }
        }
    }
}

#[test]
fn a_count_repeats_the_bracket_motion() {
    let mut text = buffer("(a(b)c)\n");
    // The pair returns the cursor, so an even count ends where it started.
    let expected: &[(u32, (usize, usize))] = &[(1, (0, 6)), (2, (0, 0)), (3, (0, 6))];
    for &(repeat, reached) in expected {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveMatchingBracket,
            count(repeat),
        );
        assert_eq!(position(&view), reached, "a count of {repeat}");
    }
}

#[test]
fn the_bracket_motion_reads_text_alone() {
    // The crate holds no comment and no string region, so a bracket inside a
    // string literal matches like every other bracket. `docs/input-actions.md`
    // records the rule.
    let mut text = buffer("call(\")\")\n");
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    place(&mut text, &mut state, &mut view, 0, 4);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveMatchingBracket,
        None,
    );
    assert_eq!(
        position(&view),
        (0, 6),
        "the close bracket inside the string"
    );
}

#[test]
fn word_motions_separate_words_from_punctuation() {
    let mut text = buffer("foo.bar  baz");
    let starts: &[(u32, usize)] = &[(1, 3), (2, 4), (3, 9), (4, 11)];
    for (repeat, column) in starts {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveNextWordStart,
            count(*repeat),
        );
        assert_eq!(position(&view), (0, *column), "next word start {repeat}");
    }

    let ends: &[(u32, usize)] = &[(1, 2), (2, 3), (3, 6), (4, 11)];
    for (repeat, column) in ends {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveNextWordEnd,
            count(*repeat),
        );
        assert_eq!(position(&view), (0, *column), "next word end {repeat}");
    }

    let backward: &[(u32, usize)] = &[(1, 9), (2, 4), (3, 3), (4, 0)];
    for (repeat, column) in backward {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(&mut text, &mut state, &mut view, Command::MoveLineEnd, None);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MovePreviousWordStart,
            count(*repeat),
        );
        assert_eq!(
            position(&view),
            (0, *column),
            "previous word start {repeat}"
        );
    }
}

#[test]
fn word_motions_count_characters_and_not_bytes() {
    let mut text = buffer("héllo wörld\nλ+β");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordEnd,
        None,
    );
    assert_eq!(
        position(&view),
        (0, 4),
        "the multi-byte word ends at column four"
    );

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        None,
    );
    assert_eq!(position(&view), (0, 6));

    // A Greek letter is a word character, and the plus sign is punctuation.
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        None,
    );
    assert_eq!(position(&view), (1, 0));
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        None,
    );
    assert_eq!(position(&view), (1, 1));
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveNextWordStart,
        None,
    );
    assert_eq!(position(&view), (1, 2));
}

#[test]
fn vertical_movement_keeps_one_preferred_column() {
    let mut text = buffer("abcdefgh\nx\nabcdefgh");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveRight,
        count(4),
    );
    assert_eq!(position(&view), (0, 4));
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    assert_eq!(
        position(&view),
        (1, 0),
        "the short line shortens the cursor column"
    );
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    assert_eq!(
        position(&view),
        (2, 4),
        "the long line restores the preferred column"
    );
    apply(&mut text, &mut state, &mut view, Command::MoveUp, count(2));
    assert_eq!(position(&view), (0, 4));

    // A horizontal motion replaces the preferred column.
    apply(&mut text, &mut state, &mut view, Command::MoveLeft, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveDown,
        count(2),
    );
    assert_eq!(position(&view), (2, 3));
}

#[test]
fn the_end_of_line_motion_keeps_the_cursor_at_every_line_end() {
    let mut text = buffer("abcdefgh\nx\nabcd");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(&mut text, &mut state, &mut view, Command::MoveLineEnd, None);
    assert_eq!(position(&view), (0, 7));
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    assert_eq!(position(&view), (1, 0));
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    assert_eq!(
        position(&view),
        (2, 3),
        "the end-of-line preference survives a short line"
    );
}

#[test]
fn each_visual_mode_produces_its_own_selection_shape() {
    let mut text = buffer("alpha\nbeta\ngamma\n");

    let mut state = EditingState::new();
    let mut view = window(10, 80);
    assert!(
        state.selection(&text, &view).unwrap().is_none(),
        "Normal mode holds no selection"
    );

    apply(&mut text, &mut state, &mut view, Command::EnterVisual, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveRight,
        count(2),
    );
    assert_eq!(state.mode(), Mode::Visual);
    match state
        .selection(&text, &view)
        .unwrap()
        .expect("Visual mode holds a selection")
    {
        Selection::Characterwise(range) => {
            assert_eq!(range.start().get(), 0);
            assert_eq!(range.end().get(), 3);
        }
        other => panic!("Visual mode produced {other:?}"),
    }

    // Each mode starts from a fresh window, because the window owns the cursor.
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::EnterVisualLine,
        None,
    );
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    match state
        .selection(&text, &view)
        .unwrap()
        .expect("Visual Line mode holds a selection")
    {
        Selection::Linewise { first, last } => {
            assert_eq!((first.get(), last.get()), (0, 1));
        }
        other => panic!("Visual Line mode produced {other:?}"),
    }

    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(&mut text, &mut state, &mut view, Command::MoveRight, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::EnterVisualBlock,
        None,
    );
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    apply(&mut text, &mut state, &mut view, Command::MoveRight, None);
    match state
        .selection(&text, &view)
        .unwrap()
        .expect("Visual Block mode holds a selection")
    {
        Selection::Block {
            first_line,
            last_line,
            left,
            right,
        } => {
            assert_eq!((first_line.get(), last_line.get()), (0, 1));
            assert_eq!((left.get(), right.get()), (1, 2));
        }
        other => panic!("Visual Block mode produced {other:?}"),
    }
}

#[test]
fn a_selection_grows_in_both_directions_from_its_anchor() {
    let mut text = buffer("alpha beta\n");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveRight,
        count(4),
    );
    apply(&mut text, &mut state, &mut view, Command::EnterVisual, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLeft,
        count(2),
    );
    match state
        .selection(&text, &view)
        .unwrap()
        .expect("Visual mode holds a selection")
    {
        Selection::Characterwise(range) => {
            assert_eq!((range.start().get(), range.end().get()), (2, 5));
        }
        other => panic!("Visual mode produced {other:?}"),
    }
}

#[test]
fn a_change_between_visual_modes_keeps_the_anchor() {
    let mut text = buffer("alpha\nbeta\ngamma\n");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    apply(&mut text, &mut state, &mut view, Command::EnterVisual, None);
    apply(&mut text, &mut state, &mut view, Command::MoveDown, None);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::EnterVisualLine,
        None,
    );
    match state.mode_state(&text, &view).unwrap() {
        ModeState::VisualLine { anchor } => assert_eq!(anchor.get(), 1),
        other => panic!("the mode state is {other:?}"),
    }

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::ReturnToNormal,
        None,
    );
    assert_eq!(state.mode(), Mode::Normal);
    assert!(state.selection(&text, &view).unwrap().is_none());
}

#[test]
fn insert_mode_allows_one_more_column_than_the_other_modes() {
    let mut text = buffer("ab\n");
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(&mut text, &mut state, &mut view, Command::MoveLineEnd, None);
    assert_eq!(
        position(&view),
        (0, 1),
        "Normal mode stays on the last character"
    );

    state.enter_mode(&text, &mut view, Mode::Insert).unwrap();
    state.move_to(&text, &mut view, 0, 2).unwrap();
    assert_eq!(
        position(&view),
        (0, 2),
        "Insert mode stands after the last character"
    );

    state.enter_mode(&text, &mut view, Mode::Normal).unwrap();
    assert_eq!(
        position(&view),
        (0, 1),
        "the mode change clamps the cursor again"
    );
}

#[test]
fn a_query_holds_one_line_and_has_no_length_bound() {
    assert_eq!(
        SearchQuery::new("", SearchDirection::Forward).unwrap_err(),
        SearchError::Empty
    );
    assert_eq!(
        SearchQuery::new("a\nb", SearchDirection::Forward).unwrap_err(),
        SearchError::MultipleLines
    );
    // The earlier cap of 256 characters refused this query.
    let long = "a".repeat(1_000);
    let query = SearchQuery::new(&long, SearchDirection::Forward).expect("no length bound");
    let text = buffer(&format!("b\nb{long}\n"));
    let start = text.char_position(0).expect("the position exists");
    let found = query
        .find(
            &text,
            start,
            SearchDirection::Forward,
            &SearchSettings::default(),
        )
        .unwrap()
        .expect("the long query matches");
    assert_eq!(found.get(), 3);
}

#[test]
fn the_case_rule_selects_the_matches() {
    let text = buffer("foo bar\nFoo baz\nfoo qux\n");
    let expected: &[(CaseSensitivity, &str, &[usize])] = &[
        (CaseSensitivity::SmartCase, "foo", &[0, 8, 16]),
        (CaseSensitivity::SmartCase, "Foo", &[8]),
        (CaseSensitivity::Sensitive, "foo", &[0, 16]),
        (CaseSensitivity::Sensitive, "Foo", &[8]),
        (CaseSensitivity::Insensitive, "foo", &[0, 8, 16]),
        (CaseSensitivity::Insensitive, "Foo", &[0, 8, 16]),
        (CaseSensitivity::SmartCase, "zzz", &[]),
    ];

    for (case_sensitivity, query, positions) in expected {
        let settings = SearchSettings {
            case_sensitivity: *case_sensitivity,
            ..SearchSettings::default()
        };
        let query = SearchQuery::new(query, SearchDirection::Forward)
            .expect("the test query holds one short line");
        let found: Vec<usize> = query
            .matches(&text, &settings)
            .unwrap()
            .iter()
            .map(|position| position.get())
            .collect();
        assert_eq!(found, *positions, "{case_sensitivity:?} {}", query.text());
    }
}

#[test]
fn the_default_search_compares_the_case() {
    // Neovim without `ignorecase`: `/foo` finds no `Foo`.
    let text = buffer("foo bar\nFoo baz\nfoo qux\n");
    let query = SearchQuery::new("foo", SearchDirection::Forward)
        .expect("the test query holds one short line");
    assert_eq!(
        query
            .matches(&text, &SearchSettings::default())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn search_moves_forward_and_backward_and_wraps() {
    let mut text = buffer("foo bar\nFoo baz\nfoo qux\n");
    let settings = SearchSettings {
        case_sensitivity: CaseSensitivity::SmartCase,
        ..SearchSettings::default()
    };
    let query = SearchQuery::new("foo", SearchDirection::Forward)
        .expect("the test query holds one short line");

    let mut state = EditingState::new();
    let mut view = window(10, 80);

    let outcome = search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchNext,
    );
    assert_eq!(outcome, CommandOutcome::Applied);
    assert_eq!(position(&view), (1, 0));

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchNext,
    );
    assert_eq!(position(&view), (2, 0));

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchNext,
    );
    assert_eq!(
        position(&view),
        (0, 0),
        "the forward search wraps at the buffer end"
    );

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchPrevious,
    );
    assert_eq!(
        position(&view),
        (2, 0),
        "the backward search wraps at the buffer start"
    );

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchPrevious,
    );
    assert_eq!(position(&view), (1, 0));
}

#[test]
fn a_backward_query_reverses_both_search_commands() {
    let mut text = buffer("foo bar\nFoo baz\nfoo qux\n");
    let settings = SearchSettings::default();
    let query = SearchQuery::new("foo", SearchDirection::Backward)
        .expect("the test query holds one short line");

    let mut state = EditingState::new();
    let mut view = window(10, 80);

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchNext,
    );
    assert_eq!(
        position(&view),
        (2, 0),
        "the backward query wraps to the last match"
    );

    search(
        &mut text,
        &query,
        &settings,
        &mut state,
        &mut view,
        Command::SearchPrevious,
    );
    assert_eq!(position(&view), (0, 0));
}

#[test]
fn a_search_without_a_match_or_without_a_query_moves_nothing() {
    let mut text = buffer("foo bar\n");
    let settings = SearchSettings::default();
    let missing = SearchQuery::new("zzz", SearchDirection::Forward)
        .expect("the test query holds one short line");

    let mut state = EditingState::new();
    let mut view = window(10, 80);
    let outcome = search(
        &mut text,
        &missing,
        &settings,
        &mut state,
        &mut view,
        Command::SearchNext,
    );
    assert_eq!(outcome, CommandOutcome::SearchMissed);
    assert_eq!(position(&view), (0, 0));

    let outcome = apply(&mut text, &mut state, &mut view, Command::SearchNext, None);
    assert_eq!(outcome, CommandOutcome::SearchMissed);
    assert_eq!(position(&view), (0, 0));
}

#[test]
fn an_accepted_query_moves_the_cursor_and_the_viewport() {
    let text = buffer("alpha\nbeta\ngamma\n");
    let settings = EditorSettings::default();
    let query = SearchQuery::new("gam", SearchDirection::Forward)
        .expect("the test query holds one short line");
    let context = CommandContext {
        buffer: &text,
        settings: &settings,
        search: Some(&query),
    };

    let mut state = EditingState::new();
    let mut view = window(2, 80);
    assert_eq!(
        state.search(&context, &mut view, &query).unwrap(),
        CommandOutcome::Applied
    );
    assert_eq!(position(&view), (2, 0));
    assert_eq!(view.first_line(), 1, "the viewport follows the match");
}

#[test]
fn search_matches_characters_and_not_bytes() {
    let text = buffer("héllo wörld\n");
    let settings = SearchSettings {
        case_sensitivity: CaseSensitivity::SmartCase,
        ..SearchSettings::default()
    };
    let query = SearchQuery::new("wörld", SearchDirection::Forward)
        .expect("the test query holds one short line");

    let matches = query.matches(&text, &settings).unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].get(), 6);

    // The smart-case rule folds a multi-byte character too.
    let folded = SearchQuery::new("wörld", SearchDirection::Forward)
        .expect("the test query holds one short line");
    assert_eq!(
        folded.matches(&buffer("WÖRLD"), &settings).unwrap().len(),
        1
    );
}

#[test]
fn the_viewport_keeps_the_scroll_margin_at_both_edges() {
    let text = buffer(&"line\n".repeat(100));
    let display = DisplaySettings::default();
    let limit = ColumnLimit::LastCharacter;

    // The viewport moves as little as possible, so a jump down stops with the
    // cursor two rows above the last window row.
    let base = viewport(10, 80)
        .reconciled(
            &text,
            Cursor::clamped(&text, 20, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(base.first_line(), 13);

    // A cursor inside both margins leaves the viewport unchanged.
    let steady = base
        .reconciled(
            &text,
            Cursor::clamped(&text, 16, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(steady.first_line(), 13);

    // The top edge scrolls up two rows before the cursor reaches the first row.
    let top = base
        .reconciled(
            &text,
            Cursor::clamped(&text, 14, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(top.first_line(), 12);

    // The bottom edge scrolls down two rows before the cursor reaches the last row.
    let bottom = viewport(10, 80)
        .reconciled(
            &text,
            Cursor::clamped(&text, 8, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(bottom.first_line(), 1);

    // The margin stops at the last line, so the viewport shows the buffer end.
    let end = viewport(10, 80)
        .reconciled(
            &text,
            Cursor::clamped(&text, 100, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(end.first_line(), 90);
}

#[test]
fn a_viewport_smaller_than_twice_the_margin_reduces_the_margin() {
    let text = buffer(&"line\n".repeat(100));
    let display = DisplaySettings::default();
    let limit = ColumnLimit::LastCharacter;

    // Three rows leave one row of margin.
    let small = viewport(3, 80)
        .reconciled(
            &text,
            Cursor::clamped(&text, 5, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(small.first_line(), 4);

    // One row leaves no margin, and the cursor line stays visible.
    let single = viewport(1, 80)
        .reconciled(
            &text,
            Cursor::clamped(&text, 5, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(single.first_line(), 5);
}

#[test]
fn the_horizontal_offset_follows_the_cursor_column() {
    let text = buffer(&"x".repeat(100));
    let display = DisplaySettings::default();
    let limit = ColumnLimit::LastCharacter;

    let start = viewport(10, 20)
        .reconciled(
            &text,
            Cursor::clamped(&text, 0, 0, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(start.left_column(), 0);

    let scrolled = start
        .reconciled(
            &text,
            Cursor::clamped(&text, 0, 30, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(scrolled.left_column(), 15);

    let back = scrolled
        .reconciled(
            &text,
            Cursor::clamped(&text, 0, 16, limit).unwrap(),
            &display,
        )
        .unwrap();
    assert_eq!(back.left_column(), 12);
}

#[test]
fn an_alignment_command_keeps_the_scroll_margin() {
    // Neovim with `scrolloff=2` and ten rows: `51G` then `zt`, `zz`, `zb`
    // show the lines 49, 47, and 44 first.
    let mut text = buffer(&"line\n".repeat(100));
    let mut state = EditingState::new();
    let mut view = window(10, 80);

    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastLine,
        count(51),
    );
    assert_eq!(view.cursor().line().get(), 50);
    assert_eq!(
        view.first_line(),
        43,
        "the margin rule places the cursor near the bottom"
    );

    let expected = [
        (Command::AlignCursorLineTop, 48),
        (Command::CenterCursorLine, 46),
        (Command::AlignCursorLineBottom, 43),
    ];
    for (command, first_line) in expected {
        apply(&mut text, &mut state, &mut view, command, None);
        assert_eq!(view.first_line(), first_line, "{command:?}");
        assert_eq!(view.cursor().line().get(), 50, "{command:?}");
    }
}

#[test]
fn an_alignment_stops_at_both_buffer_ends() {
    let text = buffer(&"line\n".repeat(99));
    let last = text.line_count() - 1;
    let view = viewport(10, 80);
    let first = |line: usize, alignment| {
        let cursor = Cursor::clamped(&text, line, 0, ColumnLimit::LastCharacter).unwrap();
        view.aligned(cursor, alignment, last, 2).first_line()
    };

    assert_eq!(first(2, ViewportAlignment::Top), 0);
    assert_eq!(first(1, ViewportAlignment::Top), 0);
    assert_eq!(first(2, ViewportAlignment::Center), 0);
    assert_eq!(first(2, ViewportAlignment::Bottom), 0);
    // Neovim: `Gzt` shows line 98 of 100 first, and `Gzb` shows line 91.
    assert_eq!(first(last, ViewportAlignment::Top), last - 2);
    assert_eq!(first(last, ViewportAlignment::Bottom), last - 9);
    assert_eq!(first(last - 1, ViewportAlignment::Bottom), last - 9);
}

#[test]
fn a_wheel_down_never_moves_the_view_up() {
    // Neovim: 100 lines, `G`, `zt` shows line 98 first. One wheel step shows
    // line 100 first, and a second one changes nothing.
    let mut text = buffer(&"line\n".repeat(99));
    let last = text.line_count() - 1;
    let limit = ColumnLimit::LastCharacter;
    for scrolloff_rows in [0, 2, 4] {
        let display = DisplaySettings {
            scrolloff_rows,
            ..DisplaySettings::default()
        };
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveLastLine,
            None,
        );
        // The alignment without a margin is the state of the audit report.
        let cursor = view.cursor();
        let aligned = view
            .viewport()
            .aligned(cursor, ViewportAlignment::Top, last, 0);
        assert_eq!(aligned.first_line(), last);
        assert_eq!(aligned.scrolled_down(last, 1).first_line(), last);
        assert_eq!(
            aligned.scrolled_down_to_last_page(last, 1).first_line(),
            last
        );

        let mut view = view.reconciled(&text, &display).unwrap();
        let mut before = view.first_line();
        for _ in 0..4 {
            view = view.scrolled_down(&text, 3, limit, &display).unwrap();
            assert!(view.first_line() >= before, "scrolloff {scrolloff_rows}");
            before = view.first_line();
            // The settle step of a host changes nothing after a wheel step.
            assert_eq!(view.reconciled(&text, &display).unwrap(), view);
        }
        assert_eq!(view.first_line(), last, "the last line reaches the top row");
        assert_eq!(view.cursor().line().get(), last);

        // A wheel up shows the lines above again.
        let up = view.scrolled_up(&text, 3, limit, &display);
        assert_eq!(up.unwrap().first_line(), last - 3);
        assert_eq!(up.unwrap().cursor().line().get(), last);
    }
}

#[test]
fn a_cursor_move_restores_the_margin_after_a_wheel_to_the_end() {
    let mut text = buffer(&"line\n".repeat(99));
    let last = text.line_count() - 1;
    let display = DisplaySettings::default();
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    apply(
        &mut text,
        &mut state,
        &mut view,
        Command::MoveLastLine,
        None,
    );
    view = view
        .scrolled_down(&text, 100, ColumnLimit::LastCharacter, &display)
        .unwrap();
    assert_eq!(view.first_line(), last);

    // Neovim: `k` shows line 97 of 100 first, with the cursor on line 99.
    apply(&mut text, &mut state, &mut view, Command::MoveUp, None);
    assert_eq!(view.cursor().line().get(), last - 1);
    assert_eq!(view.first_line(), last - 3);
}

#[test]
fn a_drag_scroll_stops_at_the_last_page() {
    let text = buffer(&"line\n".repeat(99));
    let last = text.line_count() - 1;
    let display = DisplaySettings::default();
    let limit = ColumnLimit::LastCharacter;
    let view = window(10, 80).scrolled_down_to_last_page(&text, 1000, limit, &display);
    assert_eq!(view.unwrap().first_line(), last - 9);
}

#[test]
fn no_motion_command_changes_the_buffer() {
    let mut text = buffer(SAMPLE);
    let mut state = EditingState::new();
    let mut view = window(6, 20);
    for command in MOTION_COMMANDS {
        apply(&mut text, &mut state, &mut view, *command, count(3));
    }
    assert_eq!(text.to_string(), SAMPLE);
    assert_eq!(text.version().get(), 0);
    assert!(!text.is_modified());
}

#[test]
fn a_command_that_another_layer_owns_stays_unhandled() {
    let mut text = buffer(SAMPLE);
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    for command in [
        Command::SaveBuffer,
        Command::SplitAdaptive,
        Command::ToggleComment,
        Command::GoToDefinition,
    ] {
        assert_eq!(
            apply(&mut text, &mut state, &mut view, command, None),
            CommandOutcome::Unhandled,
            "{command}"
        );
    }
    assert_eq!(position(&view), (0, 0));
}

#[test]
fn a_full_page_move_keeps_two_lines_of_overlap() {
    // A page move that skipped the overlap would leave the reader without a
    // visible anchor from the previous view.
    assert_eq!(viewport(20, 80).full_page_rows(), 18);
    assert_eq!(viewport(10, 80).full_page_rows(), 8);
    // A window too small to hold the overlap still moves.
    assert_eq!(viewport(3, 80).full_page_rows(), 1);
    assert_eq!(viewport(1, 80).full_page_rows(), 1);
}

/// The expected positions come from a second window in Neovim 0.12, which
/// started on line 25, column 3, with line 20 at its top.
#[test]
fn a_window_follows_the_lines_that_another_window_changes() {
    let original: String = (1..=60).map(|line| format!("line{line}\n")).collect();
    // (name, first removed line, removed lines, inserted text, cursor, top)
    let cases = [
        ("insert above", 4, 0, "new\n", (25, 3), 20),
        ("delete above", 4, 3, "", (21, 3), 16),
        ("delete the cursor line", 24, 1, "", (23, 0), 19),
        ("insert at the cursor line", 24, 0, "new\n", (25, 3), 19),
        ("insert below the cursor", 25, 0, "new\n", (24, 3), 19),
        ("insert at the top line", 19, 0, "new\n", (25, 3), 19),
        ("delete the top line", 19, 1, "", (23, 3), 18),
        ("delete around the view", 14, 20, "", (13, 0), 13),
    ];
    for (name, first, removed, inserted, cursor, top) in cases {
        let mut text = buffer(&original);
        let mut view = window(10, 80);
        view.cursor = Cursor::clamped(&text, 24, 3, ColumnLimit::LastCharacter).unwrap();
        view.viewport = view.viewport.with_first_line(19);
        let start = text
            .line_start(text.line_index(first).expect("the line exists"))
            .unwrap();
        let end = text
            .line_start(
                text.line_index(first + removed)
                    .expect("the line after the range exists"),
            )
            .unwrap();
        let range = CharRange::new(start, end).expect("the range ascends");
        text.apply(EditTransaction::single(
            start,
            TextChange::replace(range, inserted),
        ))
        .expect("the range lies inside the text");

        let followed = view
            .following(
                &text,
                text.line_splices(),
                ColumnLimit::LastCharacter,
                &DisplaySettings {
                    scrolloff_rows: 0,
                    ..DisplaySettings::default()
                },
            )
            .unwrap();
        assert_eq!(
            (position(&followed), followed.first_line()),
            (cursor, top),
            "{name}"
        );

        // The undo relates the lines in the other direction.
        text.undo().expect("one change applied");
        let restored = followed
            .following(
                &text,
                text.line_splices(),
                ColumnLimit::LastCharacter,
                &DisplaySettings::default(),
            )
            .unwrap();
        if removed == 0 || first + removed <= 24 {
            assert_eq!(restored.cursor().line().get(), 24, "{name} undone");
        }
    }
}

#[test]
fn a_window_that_shows_another_buffer_restarts_its_scroll_offsets() {
    let mut view = window(10, 80);
    view.viewport = view.viewport.with_first_line(19).with_left_column(3);

    let shown = view.showing_new_buffer();

    assert_eq!((shown.first_line(), shown.left_column()), (0, 0));
}

/// The largest count that the editor runs.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the count maximum fits u32"
)]
const HUGE: u32 = super::MOTION_COUNT_MAX as u32;

#[test]
fn a_huge_count_of_the_bracket_motion_reduces_by_the_cycle() {
    let mut text = buffer("(a(b)c)\n");
    for (repeat, reached) in [(HUGE, (0, 6)), (HUGE - 1, (0, 0))] {
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        let outcome = apply(
            &mut text,
            &mut state,
            &mut view,
            Command::MoveMatchingBracket,
            count(repeat),
        );
        assert_ne!(outcome, CommandOutcome::Rejected);
        assert_eq!(position(&view), reached, "a count of {repeat}");
    }
}

#[test]
fn a_huge_count_of_a_motion_stops_at_the_first_step_that_moves_nothing() {
    for (command, reached) in [
        (Command::MoveNextWordStart, (4, 3)),
        (Command::MoveNextWordEnd, (4, 3)),
        (Command::MoveRight, (0, 9)),
        (Command::MoveDown, (4, 0)),
    ] {
        let mut text = buffer(SAMPLE);
        let mut state = EditingState::new();
        let mut view = window(10, 80);
        apply(&mut text, &mut state, &mut view, command, count(HUGE));
        assert_eq!(position(&view), reached, "{command:?}");
    }
}

#[test]
fn a_huge_count_of_a_search_move_reduces_by_the_round() {
    let mut text = buffer("foo\nfoo\nfoo\n");
    let settings = EditorSettings::default();
    let query = SearchQuery::new("foo", SearchDirection::Forward)
        .expect("the test query holds one short line");
    let mut state = EditingState::new();
    let mut view = window(10, 80);
    let mut registers = Registers::default();
    let mut context = EditContext {
        buffer: &mut text,
        settings: &settings,
        search: Some(&query),
        language_indent_width: None,
        registers: &mut registers,
    };
    state
        .apply(&mut context, &mut view, Command::SearchNext, count(HUGE))
        .unwrap();
    // The matches form a round of three, and 999,999,999 is a multiple of
    // three, so the cursor ends on the first match after the start.
    assert_eq!(position(&view), (0, 0));
}

/// A text of far more than one page: an open bracket, many lines, and its
/// partner.
fn far_text() -> TextBuffer {
    let mut text = String::from("call(\n");
    for line in 0..3 * kvim_core::PAGE_BYTES / 10 {
        text.push_str(&format!("{line:09}\n"));
    }
    text.push_str("needle)\n");
    buffer(&text)
}

/// Runs one Normal-mode command on a copy of the text with the first lines
/// pinned, and then on a snapshot that reads every line.
fn far_command(
    command: Command,
    count: Option<NonZeroU32>,
    search: Option<&SearchQuery>,
) -> (
    Result<CommandOutcome, kvim_core::NotResident>,
    CommandOutcome,
    WindowState,
) {
    let text = far_text();
    let settings = EditorSettings::default();
    let run = |text: &mut TextBuffer| {
        let mut registers = Registers::default();
        let mut context = EditContext {
            buffer: text,
            settings: &settings,
            search,
            language_indent_width: None,
            registers: &mut registers,
        };
        let mut window = window(24, 80);
        let mut state = EditingState::new();
        let outcome = state
            .apply(&mut context, &mut window, command, count)
            .map(|result| result.outcome());
        (outcome, window)
    };
    let mut pinned = text.clone();
    pinned.pin_lines(Some(0..24));
    let (on_loop, _) = run(&mut pinned);
    let (on_worker, window) = run(&mut text.snapshot());
    (
        on_loop,
        on_worker.expect("a snapshot reads every line"),
        window,
    )
}

#[test]
fn a_pair_jump_to_a_far_partner_is_not_resident() {
    let (on_loop, on_worker, window) = far_command(Command::MoveMatchingBracket, None, None);
    assert_eq!(on_loop, Err(kvim_core::NotResident));
    assert_eq!(on_worker, CommandOutcome::Applied);
    assert_eq!(window.cursor().line().get(), far_text().line_count() - 1);
}

#[test]
fn a_counted_motion_to_a_far_line_is_not_resident() {
    let (on_loop, on_worker, window) = far_command(Command::MoveDown, count(50_000), None);
    assert_eq!(on_loop, Err(kvim_core::NotResident));
    assert_eq!(on_worker, CommandOutcome::Applied);
    assert_eq!(window.cursor().line().get(), far_text().line_count() - 1);
}

#[test]
fn a_text_object_with_a_far_delimiter_is_not_resident() {
    let text = far_text();
    let settings = EditorSettings::default();
    let yank_inside = |text: &mut TextBuffer| {
        let mut registers = Registers::default();
        let mut context = EditContext {
            buffer: text,
            settings: &settings,
            search: None,
            language_indent_width: None,
            registers: &mut registers,
        };
        let mut window = window(24, 80);
        let mut state = EditingState::new();
        state.move_to(context.buffer, &mut window, 0, 4)?;
        let pending = PendingOperator {
            operator: Operator::Yank,
            count: None,
        };
        let result = state.apply_operator(
            &mut context,
            &mut window,
            pending,
            Command::SelectInnerParen,
            None,
            None,
        )?;
        Ok((
            result.outcome(),
            registers.unnamed().map(|value| value.text().len()),
        ))
    };
    let mut pinned = text.clone();
    pinned.pin_lines(Some(0..24));
    assert_eq!(yank_inside(&mut pinned), Err(kvim_core::NotResident));
    let (outcome, yanked) = yank_inside(&mut text.snapshot()).expect("a snapshot reads every line");
    assert_eq!(outcome, CommandOutcome::Applied);
    assert_eq!(yanked, Some(text.len_bytes() - "call(".len() - ")\n".len()));
}

#[test]
fn a_search_for_a_far_match_is_not_resident() {
    let query = SearchQuery::new("needle", SearchDirection::Forward)
        .expect("the test query holds one short line");
    let (on_loop, on_worker, window) = far_command(Command::SearchNext, None, Some(&query));
    assert_eq!(on_loop, Err(kvim_core::NotResident));
    assert_eq!(on_worker, CommandOutcome::Applied);
    assert_eq!(window.cursor().line().get(), far_text().line_count() - 1);
}

#[test]
fn a_command_inside_the_pinned_lines_runs_on_the_loop() {
    for command in [
        Command::MoveDown,
        Command::MoveNextWordStart,
        Command::DeleteLine,
    ] {
        let (on_loop, on_worker, _) = far_command(command, count(3), None);
        assert_eq!(on_loop, Ok(on_worker), "{command:?}");
    }
    let query = SearchQuery::new("0000000", SearchDirection::Forward)
        .expect("the test query holds one short line");
    let (on_loop, on_worker, _) = far_command(Command::SearchNext, None, Some(&query));
    assert_eq!(on_loop, Ok(on_worker));
}
