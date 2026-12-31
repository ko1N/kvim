//! The Insert session against Neovim 0.12.
//!
//! Each row types its keys into a buffer and compares the text and the cursor
//! with a run of Neovim with `shiftwidth=4`, `expandtab`, and automatic indent.
//! The cursor counts from one, as Neovim reports it.

use std::num::{NonZeroU16, NonZeroU32};

use kvim_core::{BufferBytesMax, TextBuffer};
use kvim_input::{Command, Mode, Operator, PendingOperator};
use kvim_settings::EditorSettings;

use crate::{CommandOutcome, EditContext, EditingState, Registers, Viewport, WindowState};

struct Editor {
    buffer: TextBuffer,
    settings: EditorSettings,
    registers: Registers,
    window: WindowState,
    state: EditingState,
}

impl Editor {
    fn new(text: &str) -> Self {
        let rows = NonZeroU16::new(24).expect("24 is not zero");
        let cells = NonZeroU16::new(80).expect("80 is not zero");
        Self {
            buffer: TextBuffer::from_text(text, BufferBytesMax::default())
                .expect("the test text is small"),
            settings: EditorSettings::default(),
            registers: Registers::default(),
            window: WindowState::new(Viewport::new(rows, cells)),
            state: EditingState::new(),
        }
    }

    fn context<'a>(&'a mut self) -> (EditContext<'a>, &'a mut EditingState, &'a mut WindowState) {
        (
            EditContext {
                buffer: &mut self.buffer,
                settings: &self.settings,
                search: None,
                language_indent_width: None,
                registers: &mut self.registers,
            },
            &mut self.state,
            &mut self.window,
        )
    }

    /// Returns the text without its last line ending, and the cursor from one.
    fn shown(&self) -> (String, (usize, usize)) {
        let mut text = self.buffer.to_string();
        text.pop();
        let cursor = self.window.cursor();
        (text, (cursor.line().get() + 1, cursor.column().get() + 1))
    }

    /// Types keys in the notation of Neovim.
    fn keys(&mut self, keys: &str) -> CommandOutcome {
        let mut rest = keys;
        let mut count: Option<NonZeroU32> = None;
        let mut register = None;
        let mut operator: Option<PendingOperator> = None;
        let mut outcome = CommandOutcome::Applied;
        while !rest.is_empty() {
            let end = match rest.find('>') {
                Some(end) if rest.starts_with('<') && end > 1 => end + 1,
                _ => rest.chars().next().map_or(0, char::len_utf8),
            };
            let (key, tail) = rest.split_at(end);
            rest = tail;
            let mode = self.state.mode();
            if mode == Mode::Insert {
                outcome = self.insert_key(key);
                continue;
            }
            if let Some(digit) = key.chars().next().and_then(|key| key.to_digit(10))
                && (digit > 0 || count.is_some())
            {
                let value = count.map_or(0, NonZeroU32::get) * 10 + digit;
                count = NonZeroU32::new(value);
                continue;
            }
            if key == "\"" {
                let (name, tail) = rest.split_at(1);
                register = name.chars().next();
                rest = tail;
                continue;
            }
            let visual = mode != Mode::Normal;
            let object = if (operator.is_some() || visual) && key == "i" {
                let (object, tail) = rest.split_at(1);
                rest = tail;
                Some(match object {
                    "w" => Command::SelectInnerWord,
                    "(" => Command::SelectInnerParen,
                    other => panic!("no inner object {other}"),
                })
            } else {
                None
            };
            let command = object.unwrap_or_else(|| command_of(key, visual));
            if let Some(pending) = operator.take() {
                let (mut context, state, window) = self.context();
                outcome = state
                    .apply_operator(&mut context, window, pending, command, count, register)
                    .unwrap()
                    .outcome();
                (count, register) = (None, None);
                continue;
            }
            if !visual
                && let Some(armed) = match command {
                    Command::DeleteOverMotion => Some(Operator::Delete),
                    Command::ChangeOverMotion => Some(Operator::Change),
                    Command::YankOverMotion => Some(Operator::Yank),
                    _ => None,
                }
            {
                operator = Some(PendingOperator {
                    operator: armed,
                    count: count.take(),
                });
                continue;
            }
            let (mut context, state, window) = self.context();
            outcome = state
                .apply_with_register(&mut context, window, command, count, register)
                .unwrap()
                .outcome();
            (count, register) = (None, None);
        }
        outcome
    }

    fn insert_key(&mut self, key: &str) -> CommandOutcome {
        let (mut context, state, window) = self.context();
        let result = match key {
            "<CR>" => state.insert_line_break(&mut context, window).unwrap(),
            "<BS>" => state.delete_backward(&mut context, window).unwrap(),
            "<C-W>" => state.delete_word_backward(&mut context, window).unwrap(),
            "<Tab>" => state.insert_text(&mut context, window, "    ").unwrap(),
            "<Esc>" | "<Left>" | "<Right>" | "<Up>" | "<Down>" | "<Home>" | "<End>"
            | "<C-Left>" => state
                .apply(&mut context, window, command_of(key, false), None)
                .unwrap(),
            text => state.insert_text(&mut context, window, text).unwrap(),
        };
        result.outcome()
    }
}

fn command_of(key: &str, visual: bool) -> Command {
    match key {
        "<Esc>" => Command::ReturnToNormal,
        "<Left>" | "h" => Command::MoveLeft,
        "<Right>" | "l" => Command::MoveRight,
        "<Up>" | "k" => Command::MoveUp,
        "<Down>" | "j" => Command::MoveDown,
        "<Home>" | "0" => Command::MoveFirstColumn,
        "<End>" | "$" => Command::MoveLineEnd,
        "<C-Left>" | "b" => Command::MovePreviousWordStart,
        "<C-V>" => Command::EnterVisualBlock,
        "<C-R>" => Command::Redo,
        "w" => Command::MoveNextWordStart,
        "G" => Command::MoveLastLine,
        "v" => Command::EnterVisual,
        "V" => Command::EnterVisualLine,
        "I" if visual => Command::BlockInsertBefore,
        "A" if visual => Command::BlockInsertAfter,
        "i" => Command::InsertBeforeCursor,
        "a" => Command::InsertAfterCursor,
        "I" => Command::InsertAtFirstNonBlank,
        "A" => Command::InsertAtLineEnd,
        "o" => Command::OpenLineBelow,
        "O" => Command::OpenLineAbove,
        "d" => Command::DeleteOverMotion,
        "c" => Command::ChangeOverMotion,
        "y" => Command::YankOverMotion,
        "C" => Command::ChangeToLineEnd,
        "D" => Command::DeleteToLineEnd,
        "p" => Command::PasteAfter,
        "~" => Command::ToggleCase,
        ">" => Command::ShiftSelectionRight,
        "u" => Command::Undo,
        "." => Command::RepeatChange,
        other => panic!("no command for {other}"),
    }
}

/// One step of a case: the keys, then the text and the cursor from one.
type Step = (&'static str, &'static str, (usize, usize));

fn check(cases: &[(&str, &[Step])]) {
    for &(text, steps) in cases {
        let mut editor = Editor::new(text);
        let mut typed = String::new();
        for &(keys, expected, cursor) in steps {
            editor.keys(keys);
            typed.push_str(keys);
            assert_eq!(
                editor.shown(),
                (expected.to_owned(), cursor),
                "{typed:?} on {text:?}"
            );
        }
    }
}

#[test]
fn esc_moves_the_cursor_one_character_left() {
    check(&[
        ("abc\n", &[("i<Esc>", "abc", (1, 1))]),
        ("abcdef\n", &[("lli<Esc>", "abcdef", (1, 2))]),
        ("abcdef\n", &[("lla<Esc>", "abcdef", (1, 3))]),
        ("abc\n", &[("A<Esc>", "abc", (1, 3))]),
        ("abc\n\n", &[("jA<Esc>", "abc\n", (2, 1))]),
        ("aaa bbb\n", &[("wiXY<Esc>", "aaa XYbbb", (1, 6))]),
        ("x\n", &[("iZZ<Esc>iY<Esc>", "ZYZx", (1, 2))]),
        ("ae\u{301}\n", &[("A<Esc>", "ae\u{301}", (1, 2))]),
    ]);
}

#[test]
fn one_session_is_one_undo_step_until_the_cursor_moves() {
    check(&[
        (
            "abc\n",
            &[
                ("ihello<Esc>", "helloabc", (1, 5)),
                ("u", "abc", (1, 1)),
                ("<C-R>", "helloabc", (1, 1)),
            ],
        ),
        (
            "abcdef\n",
            &[
                ("llAxx<Esc>", "abcdefxx", (1, 8)),
                ("u", "abcdef", (1, 6)),
                ("<C-R>", "abcdefxx", (1, 7)),
            ],
        ),
        ("abcdef\n", &[("llaX<Esc>u", "abcdef", (1, 4))]),
        ("abcdef\nz\n", &[("lloxx<Esc>u", "abcdef\nz", (1, 3))]),
        ("foo bar\n", &[("lcwXY<Esc>u", "foo bar", (1, 2))]),
        ("    foo\n", &[("$ccXY<Esc>u", "    foo", (1, 5))]),
        ("foobar\n", &[("lllCXY<Esc>u", "foobar", (1, 4))]),
        (
            "abcdef\n",
            &[("llliX<CR>Y<BS><BS><BS>Z<Esc>u", "abcdef", (1, 4))],
        ),
        ("abcdef\n", &[("llli<BS><BS>Z<Esc>u", "abcdef", (1, 4))]),
        (
            "abc\n",
            &[
                ("iab<Left><Right>cd<Esc>", "abcdabc", (1, 4)),
                ("u", "ababc", (1, 3)),
                ("u", "abc", (1, 1)),
            ],
        ),
        (
            "abc\n",
            &[("iab<Left><Esc>", "ababc", (1, 1)), ("u", "abc", (1, 1))],
        ),
        (
            "xyz\n",
            &[
                ("lliab<Home>cd<Esc>", "cdxyabz", (1, 2)),
                ("u", "xyabz", (1, 1)),
                ("u", "xyz", (1, 3)),
            ],
        ),
        (
            "xx\n",
            &[
                ("A foo bar<C-W>baz<Esc>", "xx foo baz", (1, 10)),
                ("u", "xx foo bar", (1, 10)),
                ("u", "xx", (1, 2)),
            ],
        ),
    ]);
}

#[test]
fn a_count_types_the_input_again() {
    check(&[
        (
            "x\n",
            &[
                ("3iab<Esc>", "abababx", (1, 6)),
                ("u", "x", (1, 1)),
                ("<C-R>", "abababx", (1, 1)),
            ],
        ),
        ("xy\n", &[("3aab<Esc>", "xabababy", (1, 7))]),
        ("x\n", &[("3Aab<Esc>", "xababab", (1, 7))]),
        ("  x\n", &[("3Iab<Esc>", "  abababx", (1, 8))]),
        ("x\ny\n", &[("3oab<Esc>", "x\nab\nab\nab\ny", (4, 2))]),
        ("x\ny\n", &[("j3Oab<Esc>", "x\nab\nab\nab\ny", (4, 2))]),
        (
            "    x\n",
            &[("3oab<Esc>", "    x\n    ab\n    ab\n    ab", (4, 6))],
        ),
        ("x\n", &[("2oa<CR>b<Esc>", "x\na\nb\na\nb", (5, 1))]),
        ("x\n", &[("3iabc<BS><Esc>", "abababx", (1, 6))]),
        ("hello world\n", &[("w2i<BS>Z<Esc>", "helloZworld", (1, 6))]),
        // A cursor move cancels the count.
        ("xyz\n", &[("3iab<Left>c<Esc>", "acbxyz", (1, 2))]),
        (
            "xyz\n",
            &[
                ("3iab<Left><Esc>", "abxyz", (1, 1)),
                (".", "ababababxyz", (1, 6)),
            ],
        ),
    ]);
}

#[test]
fn dot_runs_the_change_and_its_input_again() {
    check(&[
        ("aa bb cc\n", &[("cwX<Esc>w.", "X X cc", (1, 3))]),
        (
            "a b c d e f g\n",
            &[("2cwX<Esc>w3.", "X X f g", (1, 3)), ("w.", "X X X", (1, 5))],
        ),
        ("foo bar\n", &[("ciwX<Esc>w.", "X X", (1, 3))]),
        ("  a\n    b\n", &[("ccX<Esc>j.", "  X\n    X", (2, 5))]),
        ("abcd\nefgh\n", &[("llCX<Esc>j.", "abX\nefX", (2, 3))]),
        ("a\nb\n", &[("ox<Esc>.", "a\nx\nx\nb", (3, 1))]),
        ("a\n", &[("ox<Esc>3.", "a\nx\nx\nx\nx", (5, 1))]),
        ("a\n", &[("3ox<Esc>2.", "a\nx\nx\nx\nx\nx", (6, 1))]),
        ("a\nb\n", &[("jOx<Esc>j.", "a\nx\nx\nb", (3, 1))]),
        ("aa\nbb\n", &[("Ax<Esc>j.", "aax\nbbx", (2, 3))]),
        ("  aa\n  bb\n", &[("$Ix<Esc>j$.", "  xaa\n  xbb", (2, 3))]),
        ("abc\n", &[("ax<Esc>l.", "axbxc", (1, 4))]),
        ("abc\n", &[("3ia<Esc>$2.", "aaaabaac", (1, 7))]),
        ("  ab\n", &[("3Ix<Esc>.", "  xxxxxxab", (1, 5))]),
        // An empty session replaces the last change.
        ("aaa\nbbb\nccc\n", &[("ddi<Esc>.", "bbb\nccc", (1, 1))]),
        ("aa bb\n", &[("cw<Esc>w.", " ", (1, 1))]),
        (
            "abcdef\nabcdef\n",
            &[("llliXY<BS><BS><BS>Z<Esc>j0lll.", "abZdef\nabZdef", (2, 3))],
        ),
        (
            "abcdef\nabcdef\n",
            &[("llli<BS><BS><Esc>j0llll.", "adef\nabef", (2, 2))],
        ),
        ("foo bar baz\n", &[("wcw<BS>Q<Esc>w.", "fooQQ", (1, 5))]),
        ("x\nfoo bar\n", &[("A<C-W>q<Esc>j.", "q\nfoo q", (2, 5))]),
        // A cursor move turns the change into a plain insert.
        (
            "aa bb\ncc dd\n",
            &[("cwab<Left>cd<Esc>j0.", "acdb bb\ncdcc dd", (2, 2))],
        ),
        (
            "aa\ncc\n",
            &[("oab<Left>cd<Esc>j0.", "aa\nacdb\ncdcc", (3, 2))],
        ),
        (
            "    a\n    b\n",
            &[("A<CR>x<Esc>j.", "    a\n    x\n    b\n    x", (4, 5))],
        ),
        ("() ()\n", &[("ci(zz<Esc>$.", "(zz) (zz)", (1, 8))]),
    ]);
}

#[test]
fn dot_keeps_the_register_and_replaces_the_count() {
    check(&[
        (
            "one\ntwo\nthree\n",
            &[("\"addj.", "two", (1, 1)), ("\"ap", "two\nthree", (2, 1))],
        ),
        ("one\ntwo\nthree\n", &[("yyj\"_dd.p", "one\none", (2, 1))]),
        (
            "aa bb\n",
            &[("\"acwX<Esc>w.", "X X", (1, 3)), ("\"ap", "X Xbb", (1, 5))],
        ),
        (
            "a b c d e f g h\n",
            &[("2dw", "c d e f g h", (1, 1)), ("3.", "f g h", (1, 1))],
        ),
        ("abcdef\n", &[("3~.", "ABCDEF", (1, 6))]),
    ]);
}

#[test]
fn dot_after_a_visual_operator_uses_the_same_size() {
    check(&[
        ("abcdef\nghijkl\n", &[("lvlldj0.", "aef\njkl", (2, 1))]),
        ("abc\ndefgh\nijklm\nno\n", &[("lvjdj0.", "afgh\n", (2, 1))]),
        ("1\n2\n3\n4\n5\n6\n", &[("Vjd.", "5\n6", (1, 1))]),
        (
            "1\n2\n3\n4\n5\n6\n",
            &[("VjcX<Esc>j.", "X\nX\n5\n6", (2, 1))],
        ),
        (
            "abcdef\nghijkl\n",
            &[("lvllcXY<Esc>j0.", "aXYef\nXYjkl", (2, 2))],
        ),
        (
            "abcd\nefgh\nijkl\nmnop\n",
            &[("l<C-V>jlcX<Esc>jj0.", "aXd\neXh\nXkl\nXop", (3, 1))],
        ),
        (
            "abcd\nefgh\nijkl\nmnop\n",
            &[("l<C-V>jIX<Esc>jj0.", "aXbcd\neXfgh\nXijkl\nXmnop", (3, 1))],
        ),
        (
            "abcd\nefgh\nijkl\nmnop\n",
            &[("l<C-V>jAX<Esc>jj0.", "abXcd\nefXgh\niXjkl\nmXnop", (3, 1))],
        ),
        (
            "a\nabc\nab\nabcdef\n",
            &[("<C-V>j$Ax<Esc>jj0.", "ax\nabcx\nabx\nabcdefx", (3, 1))],
        ),
        // A shift keeps the selection in kvim, so `Esc` comes first.
        (
            "a\nb\nc\nd\n",
            &[("Vj><Esc>j.", "    a\n    b\n    c\n    d", (3, 1))],
        ),
    ]);
}

#[test]
fn a_block_insert_shows_the_first_row_and_writes_the_others_at_the_end() {
    check(&[
        (
            "abcd\nefgh\nijkl\n",
            &[
                ("l<C-V>jjIXY", "aXYbcd\nefgh\nijkl", (1, 4)),
                ("<Esc>", "aXYbcd\neXYfgh\niXYjkl", (1, 2)),
                ("u", "abcd\nefgh\nijkl", (1, 2)),
                ("<C-R>", "aXYbcd\neXYfgh\niXYjkl", (1, 2)),
            ],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[
                ("l<C-V>jjlAXY<Esc>", "abcXYd\nefgXYh\nijkXYl", (1, 2)),
                ("u", "abcd\nefgh\nijkl", (1, 4)),
            ],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[
                ("l<C-V>jjlcXY", "aXYd\neh\nil", (1, 4)),
                ("<Esc>", "aXYd\neXYh\niXYl", (1, 3)),
            ],
        ),
        (
            "abcde\nx\n\nfghij\n",
            &[("ll<C-V>jjjIQ<Esc>", "abQcde\nx\n\nfgQhij", (1, 3))],
        ),
        (
            "abcde\nx\n\nfghij\n",
            &[("ll<C-V>jjjcQ<Esc>", "abQde\nx\n\nfgQij", (1, 3))],
        ),
        (
            "abcde\nx\n\nfghij\n",
            &[("ll<C-V>jjjAQ<Esc>", "abcQde\nx  Q\n   Q\nfghQij", (1, 3))],
        ),
        (
            "x\nabcde\n",
            &[
                ("jlll<C-V>kA", "x   \nabcde", (1, 5)),
                ("Q<Esc>", "x   Q\nabcdQe", (1, 2)),
                ("u", "x\nabcde", (1, 1)),
            ],
        ),
        (
            "abc\na\n\nabcde\n",
            &[("l<C-V>jjj$AQ<Esc>", "abcQ\naQ\nQ\nabcdeQ", (1, 2))],
        ),
        (
            "abc\na\n\nabcde\n",
            &[("l<C-V>jjj$cQ<Esc>", "aQ\naQ\n\naQ", (1, 2))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("<C-V>j3Ix<Esc>", "xxxabcd\nxxxefgh\nijkl", (1, 1))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("l<C-V>jjIa<CR>b<Esc>", "aa\nbbcd\nefgh\nijkl", (2, 1))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("l<C-V>jjIab<Down>c<Esc>", "aabbcd\nefgch\nijkl", (2, 4))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[
                (
                    "l<C-V>jjIab<Left>c<Esc>",
                    "aacbbcd\neacbfgh\niacbjkl",
                    (1, 2),
                ),
                ("u", "aabbcd\nefgh\nijkl", (1, 3)),
                ("u", "abcd\nefgh\nijkl", (1, 2)),
            ],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("l<C-V>jjI<Right>X<Esc>", "abXcd\nefXgh\nijXkl", (1, 3))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("ll<C-V>jjI<BS>Z<Esc>", "aZcd\nefgh\nijkl", (1, 2))],
        ),
        (
            "abcd\nefgh\nijkl\n",
            &[("l<C-V>jjI<Esc>", "abcd\nefgh\nijkl", (1, 1))],
        ),
    ]);
}

/// A cursor move before the first input changes the insert column.
#[test]
fn a_block_insert_follows_the_column_of_its_first_input() {
    let text = "abcdefg\nhijklmn\n";
    check(&[
        (
            text,
            &[(
                "llll<C-V>jlA<Left><Left><Left><Left>X<Esc>",
                "abXcdefg\nhiXjklmn",
                (1, 3),
            )],
        ),
        (
            text,
            &[(
                "llll<C-V>jlA<Left><Left>X<Esc>",
                "abcdXefg\nhijkXlmn",
                (1, 5),
            )],
        ),
        (
            text,
            &[("l<C-V>jlA<Left>X<Esc>", "abXcdefg\nhijcklmn", (1, 2))],
        ),
        (
            text,
            &[("l<C-V>jlA<End>X<Esc>", "abcdefgX\nhijdklmn", (1, 2))],
        ),
        (
            text,
            &[("l<C-V>j$A<Left><Left>X<Esc>", "abcdeXfg\nhijklXmn", (1, 2))],
        ),
        (
            text,
            &[("ll<C-V>jI<Left>X<Esc>", "aXbcdefg\nhibjklmn", (1, 2))],
        ),
        (
            text,
            &[("l<C-V>jI<Right><Right>X<Esc>", "abcXdefg\nhijXklmn", (1, 4))],
        ),
        (
            text,
            &[("l<C-V>jI<Home>X<Esc>", "Xabcdefg\nhaijklmn", (1, 1))],
        ),
    ]);
}

/// The text of most cases for the automatic indent.
const INDENTED: &str = "    ab\ncd\n";

#[test]
fn an_unused_automatic_indent_goes_away() {
    check(&[
        (INDENTED, &[("o<Esc>", "    ab\n\ncd", (2, 1))]),
        (INDENTED, &[("O<Esc>", "\n    ab\ncd", (1, 1))]),
        (INDENTED, &[("A<CR><Esc>", "    ab\n\ncd", (2, 1))]),
        (INDENTED, &[("cc<Esc>", "\ncd", (1, 1))]),
        (INDENTED, &[("Vc<Esc>", "\ncd", (1, 1))]),
        (INDENTED, &[("2cc<Esc>", "", (1, 1))]),
        (INDENTED, &[("o<CR><Esc>", "    ab\n\n\ncd", (3, 1))]),
        (
            INDENTED,
            &[("o<CR><CR>x<Esc>", "    ab\n\n\n    x\ncd", (4, 5))],
        ),
        (
            INDENTED,
            &[("A<CR><CR>x<Esc>", "    ab\n\n    x\ncd", (3, 5))],
        ),
        (INDENTED, &[("o<BS><Esc>", "    ab\n\ncd", (2, 1))]),
        (
            INDENTED,
            &[
                ("$o<Esc>", "    ab\n\ncd", (2, 1)),
                ("u", "    ab\ncd", (1, 6)),
            ],
        ),
        (INDENTED, &[("o<Esc>..", "    ab\n\n\n\ncd", (4, 1))]),
        (INDENTED, &[("3o<Esc>", "    ab\n\n\n\ncd", (4, 1))]),
        (INDENTED, &[("2O<Esc>", "\n\n    ab\ncd", (2, 1))]),
        ("    {}\n", &[("$i<CR><Esc>", "    {\n    }", (2, 4))]),
        ("    {}\n", &[("$i<CR><CR><Esc>", "    {\n\n    }", (3, 4))]),
        (
            "    {}\n",
            &[("$i<CR><CR>x<Esc>", "    {\n\n    x}", (3, 5))],
        ),
        ("    \ncd\n", &[("cc<Esc>", "\ncd", (1, 1))]),
        ("    \ncd\n", &[("o<Esc>", "    \n\ncd", (2, 1))]),
        ("    \ncd\n", &[("A<CR><Esc>", "    \n\ncd", (2, 1))]),
    ]);
}

#[test]
fn a_used_automatic_indent_stays() {
    check(&[
        (INDENTED, &[("o <Esc>", "    ab\n     \ncd", (2, 5))]),
        (INDENTED, &[("o<Tab><Esc>", "    ab\n        \ncd", (2, 8))]),
        (INDENTED, &[("ox<BS><Esc>", "    ab\n    \ncd", (2, 4))]),
        (INDENTED, &[("oab<C-W><Esc>", "    ab\n    \ncd", (2, 4))]),
        (INDENTED, &[("o<Left><Esc>", "    ab\n    \ncd", (2, 3))]),
        (
            INDENTED,
            &[("o<Left><Right><Esc>", "    ab\n    \ncd", (2, 4))],
        ),
        (INDENTED, &[("o<Home><Esc>", "    ab\n    \ncd", (2, 1))]),
        (INDENTED, &[("o<End><Esc>", "    ab\n    \ncd", (2, 4))]),
        // Blanks that no automatic indent wrote stay.
        ("    \ncd\n", &[("A<Esc>", "    \ncd", (1, 4))]),
    ]);
}

#[test]
fn a_move_to_another_line_removes_the_unused_indent() {
    check(&[
        (INDENTED, &[("o<Right><Esc>", "    ab\n\ncd", (2, 1))]),
        (INDENTED, &[("o<Up>x<Esc>", "    xab\n\ncd", (1, 5))]),
        (INDENTED, &[("o<Down><Esc>", "    ab\n\ncd", (3, 2))]),
        (INDENTED, &[("A<CR><Up><Esc>", "    ab\n\ncd", (1, 4))]),
    ]);
}

#[test]
fn a_pointer_move_removes_the_unused_indent_of_the_line_that_it_leaves() {
    for (line, column, expected) in [
        // Another line.
        (2, 1, "    ab\n\ncd"),
        // Inside the line.
        (1, 1, "    ab\n    \ncd"),
    ] {
        let mut editor = Editor::new(INDENTED);
        editor.keys("o");
        let (mut context, state, window) = editor.context();
        state.move_to(context.buffer, window, line, column).unwrap();
        state.leave_indent(&mut context, window).unwrap();
        editor.keys("<Esc>");
        assert_eq!(editor.shown().0, expected, "line {line}");
    }

    let mut editor = Editor::new(INDENTED);
    editor.keys("o");
    let (mut context, state, window) = editor.context();
    state.leave_buffer(&mut context, window).unwrap();
    assert_eq!(editor.shown().0, "    ab\n\ncd");
}

#[test]
fn a_change_that_passes_the_byte_limit_changes_nothing() {
    let mut editor = Editor::new("x\n");
    editor.buffer =
        TextBuffer::from_text("x\n", BufferBytesMax::new(32).expect("the limit is valid"))
            .expect("the text is small");

    // The typed text fits, and ten times that text does not.
    assert_eq!(editor.keys("9iabcd"), CommandOutcome::Changed);
    assert_eq!(editor.keys("<Esc>"), CommandOutcome::Rejected);
    assert_eq!(editor.shown(), ("abcdx".to_owned(), (1, 4)));
    assert_eq!(editor.state.mode(), Mode::Normal);

    assert_eq!(editor.keys("20."), CommandOutcome::Rejected);
    assert_eq!(editor.shown(), ("abcdx".to_owned(), (1, 4)));

    // A block insert writes no row when one row cannot take the text.
    let mut editor = Editor::new("x\n");
    editor.buffer = TextBuffer::from_text(
        "a\nb\nc\n",
        BufferBytesMax::new(32).expect("the limit is valid"),
    )
    .expect("the text is small");
    editor.keys("<C-V>jjIabcdefghij");
    assert_eq!(editor.keys("<Esc>"), CommandOutcome::Rejected);
    assert_eq!(editor.shown().0, "abcdefghija\nb\nc");
}

#[test]
fn input_past_the_record_bound_is_not_repeated() {
    let mut editor = Editor::new("x\n");
    editor.buffer =
        TextBuffer::from_text("x\n", BufferBytesMax::new(8).expect("the limit is valid"))
            .expect("the text is small");

    // Each `Ctrl-W` counts one byte beside the words that it removed again.
    editor.keys("iabc <C-W>abc <C-W>a<Esc>");
    assert_eq!(editor.keys("."), CommandOutcome::Rejected);
    assert_eq!(editor.shown().0, "ax");
}

#[test]
fn a_change_from_outside_joins_the_step_and_drops_the_block_rows() {
    let mut editor = Editor::new("ab\ncd\n");
    editor.keys("<C-V>jIX");

    let at = editor.buffer.char_position(6).expect("the position exists");
    let formatted =
        kvim_core::EditTransaction::single(at, kvim_core::TextChange::insert(at, "// "));
    let (mut context, state, window) = editor.context();
    state
        .apply_transaction(&mut context, window, formatted)
        .unwrap();

    editor.keys("Y<Esc>");
    assert_eq!(editor.shown().0, "XYab\ncd// ");
    editor.keys("u");
    assert_eq!(editor.shown().0, "ab\ncd");
}

#[test]
fn leaving_insert_mode_without_esc_keeps_the_change_for_dot() {
    let mut editor = Editor::new("ab\n");
    editor.keys("iX");
    let (mut context, state, window) = editor.context();
    state.leave_buffer(&mut context, window).unwrap();
    assert_eq!(editor.state.mode(), Mode::Normal);
    editor.keys(".");
    assert_eq!(editor.shown().0, "XXab");
}
