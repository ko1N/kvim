//! One seeded random session.
//!
//! Each seed drives keys, the pointer, resizes, pastes, clipboard answers,
//! reloads, format answers, and delayed file results over two or more windows.
//! After each step, every stored position must lie inside its text and a frame
//! must render. A failure prints the seed and the inputs.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, SystemTime};

use kvim_language::{FormatterFailure, FormatterRequest};
use kvim_workspace::{FileBuffer, WorkspaceRequest};

use crate::session::file_ops::BlockingFile;
use crate::session::pointer::PointerDragState;
use crate::session::{PendingFile, StoppedWork};

use super::*;

/// The number of seeds of the complete run. It is the bound of the crate audit
/// of this session, which the user approved for this test.
const SEQUENCES: u64 = 600;
/// The number of seeds that the normal test run executes (D-021).
///
/// Anchor: the 40 fixed seeds reach every state of [`Reached`], which
/// `run_seeds` asserts. The run time is no reason (D-022).
const SEQUENCES_NORMAL: u64 = 40;
/// A sequence holds `STEPS_MIN` steps and up to `STEPS_SPAN - 1` more. Both
/// values come from the same audit run.
const STEPS_MIN: usize = 20;
/// See [`STEPS_MIN`].
const STEPS_SPAN: usize = 150;

/// SplitMix64, which has a fixed algorithm, so a seed replays its run.
struct Generator(u64);

impl Generator {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((value ^ (value >> 31)) % bound as u64) as usize
    }

    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())]
    }
}

/// The states that the whole set of seeds must reach.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Reached {
    ReloadedText,
    FormattedText,
    AnsweredClipboard,
    TwoWindowsOfOneBuffer,
    HiddenWindow,
    Drag,
    StoppedFileWork,
    StoppedFormat,
    SaveDuringTreeChange,
    TreeChangeDuringSave,
}

const FILES: [&str; 3] = ["a.nix", "b.txt", "c.txt"];

fn key(session: &mut Session, key: Key, now: Duration) {
    // The event loop draws a new question before it reads the next key.
    if session.question_awaits_frame() && !session.area().is_empty() {
        let _ = draw(session);
    }
    let _ = session.handle_event(TerminalEvent::Key(key), now);
}

fn assert_positions_inside(session: &Session, reached: &mut BTreeSet<Reached>) {
    let windows = session.windows();
    let mut shown = BTreeSet::new();
    for window in windows.window_ids() {
        let buffer = windows.buffer(window).expect("a window names a buffer");
        if !shown.insert(buffer) {
            reached.insert(Reached::TwoWindowsOfOneBuffer);
        }
        if windows.layout().area(window).is_none() {
            reached.insert(Reached::HiddenWindow);
        }
        let text = session
            .buffers()
            .get(buffer)
            .expect("a window shows a loaded buffer")
            .text();
        let state = windows.state(window).expect("a window holds a view");
        let inside = |line: usize, column: usize| {
            line < text.line_count()
                && column
                    <= text
                        .line_len_chars(text.line_index(line).expect("checked"))
                        .unwrap()
        };
        let cursor = state.cursor();
        assert!(
            inside(cursor.line().get(), cursor.column().get()),
            "cursor {cursor:?} of {window:?} left its text"
        );
        if let Some(anchor) = state.anchor() {
            assert!(
                inside(anchor.line.get(), anchor.column.get()),
                "anchor {anchor:?} of {window:?} left its text"
            );
        }
        assert!(
            state.first_line() < text.line_count(),
            "the view of {window:?} left its text"
        );
    }
    if let PointerDragState::Dragging { buffer, anchor, .. } = session.pointer.drag() {
        reached.insert(Reached::Drag);
        let text = session
            .buffers()
            .get(buffer)
            .map(FileBuffer::text)
            .expect("a drag names a loaded buffer");
        assert!(anchor.get() < text.len_chars(), "the drag anchor left");
    }
}

/// Runs one seed and records its inputs in `trace`.
fn run(seed: u64, trace: &mut Vec<String>, reached: &mut BTreeSet<Reached>) {
    const KEYS: &[&str] = &[
        "i",
        "a",
        "o",
        "O",
        "v",
        "V",
        "d",
        "dd",
        "5dd",
        "y",
        "yy",
        "p",
        "P",
        "u",
        "x",
        "G",
        "gg",
        "j",
        "k",
        "h",
        "l",
        "w",
        "b",
        "n",
        "ggdG",
        "dG",
        "dw",
        "ci(",
        "cc",
        "J",
        ">",
        "<",
        "A;",
        "~",
        "/a",
        ":q",
        ":w",
        ":wq",
        ":e b.txt",
        ":e a.nix",
        ":e c.txt",
        ":3",
        ":e!",
        " gg",
        " e",
        " q",
        " x",
        " ff",
        "q",
        "r",
        "s",
        ".",
        " /",
        "3j",
        "\"ayy",
        "\"ap",
        "*",
        "zz",
        "zt",
        "gd",
        "{",
        "}",
        "iw",
        "I",
        "3iab",
        "2A;",
        "3.",
        "\u{16}jjIx",
        "\u{16}jj$Ay",
        "\u{16}jcz",
    ];
    const CODES: &[KeyCode] = &[
        KeyCode::Esc,
        KeyCode::Esc,
        KeyCode::Enter,
        KeyCode::Backspace,
        KeyCode::Tab,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
    ];
    const CONTROLS: &[char] = &[
        's', 'd', 'u', 'r', 'v', 'o', 'h', 'j', 'k', 'l', 'e', 'q', 'w', 'c', 'n', 'p', 'f', 'b',
    ];
    const TEXTS: &[&str] = &[
        "",
        "x\n",
        "one\ntwo\nthree\n",
        "{\n  alpha = 1;\n}\n",
        "\t\u{e9}\u{4f60}\u{301} (a)\n\n",
    ];

    let directory = TempDir::new("session-random");
    let _ = directory.write("a.nix", &"  alpha = (1);\n".repeat(30));
    let _ = directory.write("b.txt", "beta\n\tgamma\n");
    let _ = directory.write("c.txt", "");
    let mut settings = EditorSettings::default();
    settings.files.undo_file = false;
    let mut session = Session::new(
        Rect::new(0, 0, 80, 24),
        settings,
        test_root(directory.path.clone()),
    )
    .with_session_clipboard(SessionClipboard::deferred());
    let _ = open_file(&mut session, directory.path.join("a.nix"));
    press_ctrl_code(&mut session, KeyCode::Enter);

    let mut random = Generator(seed);
    let mut now = Duration::ZERO;
    let mut file_request: Option<FileRequest> = None;
    let mut format_request: Option<FormatterRequest> = None;
    let mut change_request: Option<WorkspaceRequest> = None;
    let mut writes = 0;
    for _ in 0..STEPS_MIN + random.below(STEPS_SPAN) {
        now += Duration::from_millis(random.below(700) as u64);
        let area = session.area();
        let column = random.below(usize::from(area.width) + 1) as u16;
        let row = random.below(usize::from(area.height) + 1) as u16;
        // The user loses patience with a slow formatter or file operation.
        let slow = file_request.is_some() || format_request.is_some() || change_request.is_some();
        if slow && random.below(4) == 0 {
            trace.push("stop waiting".to_owned());
            key(&mut session, Key::ctrl(KeyCode::Char('c')), now);
            // The event loop gives up a stopped job before the next event, so
            // no later answer of this step reaches the work that replaced it.
            for work in session.take_stopped_work() {
                match work {
                    StoppedWork::File => {
                        file_request = None;
                        reached.insert(Reached::StoppedFileWork);
                    }
                    StoppedWork::Format => {
                        format_request = None;
                        reached.insert(Reached::StoppedFormat);
                    }
                    // The files of this test are small, so no command leaves the loop.
                    StoppedWork::Clipboard | StoppedWork::HostProbe | StoppedWork::FarCommand => {}
                }
            }
            file_request = file_request.or_else(|| session.take_file_request());
            format_request = format_request.or_else(|| session.take_format_request());
        }
        // The user enlarges a terminal that cannot show the open question.
        if session.confirmation.is_open() && area.height < 24 && random.below(4) == 0 {
            trace.push("enlarge".to_owned());
            let grown = TerminalEvent::Resize {
                columns: 80,
                rows: 24,
            };
            let _ = session.handle_event(grown, now);
        }
        let revision = session.buffer().revision();
        let active = session.active();
        let step = random.below(30);
        match step {
            24 | 25 => {
                // A change of the active file through the tree, or of the
                // entry that the sidebar selects already.
                let keys = random.pick(&["rz\n", "dy", "xp", "cp", "az\n"]);
                trace.push(format!("tree {keys:?}"));
                if !session.sidebar_has_focus() {
                    key(&mut session, Key::ctrl(KeyCode::Char('e')), now);
                }
                for value in keys.chars() {
                    let code = match value {
                        '\n' => KeyCode::Enter,
                        value => KeyCode::Char(value),
                    };
                    key(&mut session, Key::plain(code), now);
                }
            }
            26 => {
                trace.push("editor and save".to_owned());
                key(&mut session, Key::ctrl(KeyCode::Char('h')), now);
                for value in "ix".chars() {
                    key(&mut session, Key::plain(KeyCode::Char(value)), now);
                }
                key(&mut session, Key::plain(KeyCode::Esc), now);
                for value in ":w".chars() {
                    key(&mut session, Key::plain(KeyCode::Char(value)), now);
                }
                key(&mut session, Key::plain(KeyCode::Enter), now);
            }
            27 => {
                trace.push("change answer".to_owned());
                if let Some(request) = change_request.take() {
                    let _ = session.apply_workspace_result(request.run());
                }
            }
            0..=8 => {
                let keys = random.pick(KEYS);
                trace.push(format!("keys {keys:?}"));
                for value in keys.chars() {
                    // `Ctrl-V` starts the Visual Block mode of a block insert.
                    let typed = match value {
                        '\u{16}' => Key::ctrl(KeyCode::Char('v')),
                        value => Key::plain(KeyCode::Char(value)),
                    };
                    key(&mut session, typed, now);
                }
            }
            9 | 10 => {
                let code = random.pick(CODES);
                trace.push(format!("key {code:?}"));
                key(&mut session, Key::plain(code), now);
            }
            11 | 12 => {
                let value = random.pick(CONTROLS);
                trace.push(format!("control {value}"));
                key(&mut session, Key::ctrl(KeyCode::Char(value)), now);
            }
            13 => {
                trace.push("split".to_owned());
                key(&mut session, Key::ctrl(KeyCode::Enter), now);
            }
            14..=17 => {
                let event = match step {
                    14 => click(column, row),
                    15 => drag(column, row),
                    16 => release(column, row),
                    _ => wheel(
                        column,
                        row,
                        random.pick(&[PointerWheelDirection::Down, PointerWheelDirection::Up]),
                    ),
                };
                trace.push(format!("{event:?}"));
                let _ = session.handle_event(event, now);
            }
            18 => {
                let columns = random.pick(&[0, 1, 2, 10, 24, 80, 200]);
                let rows = random.pick(&[0, 1, 2, 3, 5, 10, 24, 60]);
                trace.push(format!("resize {columns}x{rows}"));
                let _ = session.handle_event(TerminalEvent::Resize { columns, rows }, now);
            }
            19 => {
                let text = random.pick(&["zz", "a\nb\n", "\t", "\u{e9}\u{4f60}\u{301}"]);
                trace.push(format!("paste {text:?}"));
                let _ = paste(&mut session, text);
            }
            20 => {
                let name = random.pick(&FILES);
                let text = random.pick(TEXTS);
                trace.push(format!("reload {name} {text:?}"));
                let path = directory.path.join(name);
                std::fs::write(&path, text).expect("the test file is writable");
                // A distinct time gives each write a distinct file identity,
                // whatever the clock of the file system resolves.
                writes += 1;
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .and_then(|file| {
                        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(writes))
                    })
                    .expect("the test file accepts a time");
                let _ = report_watch_change(&mut session, &directory.path);
            }
            21 => {
                let answer = random.pick(&["q\nr\n", "zz", ""]);
                trace.push(format!("clipboard {answer:?}"));
                if session.take_clipboard_request().is_some() {
                    reached.insert(Reached::AnsweredClipboard);
                    let _ = session.apply_clipboard_result(Ok(clipboard_output(answer)));
                }
            }
            22 => {
                let text = random.pick(TEXTS);
                trace.push(format!("format answer {text:?}"));
                if let Some(request) = format_request.take() {
                    let result = if text.is_empty() {
                        Err(FormatterFailure::NotInstalled)
                    } else {
                        request.publish(&clipboard_output(text))
                    };
                    let before = session.buffer().revision();
                    let _ = session.apply_format_result(result);
                    if session.buffer().revision() != before {
                        reached.insert(Reached::FormattedText);
                    }
                }
            }
            _ => {
                trace.push("file answer".to_owned());
                if let Some(request) = file_request.take() {
                    let _ = session.apply_file_result(request.run());
                    // An outside change keeps the generation, and a reload
                    // advances it. Both change the revision.
                    if session.active() == active && session.buffer().revision() != revision {
                        reached.insert(Reached::ReloadedText);
                    }
                }
            }
        }
        // The event loop drains each outbox, then runs one held input.
        loop {
            refuse_language_requests(&mut session);
            // The event loop gives up the jobs that `Ctrl-C` stopped.
            for work in session.take_stopped_work() {
                match work {
                    StoppedWork::File => {
                        file_request = None;
                        reached.insert(Reached::StoppedFileWork);
                    }
                    StoppedWork::Format => {
                        format_request = None;
                        reached.insert(Reached::StoppedFormat);
                    }
                    // The files of this test are small, so no command leaves the loop.
                    StoppedWork::Clipboard | StoppedWork::HostProbe | StoppedWork::FarCommand => {}
                }
            }
            file_request = file_request.or_else(|| session.take_file_request());
            format_request = format_request.or_else(|| session.take_format_request());
            if !session.run_held_input() {
                break;
            }
        }
        if let Some(request) = session.take_analysis_request() {
            let _ = session.apply_analysis_result(request.run(&CancellationToken::new()));
        }
        while let Some(request) = session.take_workspace_request() {
            if matches!(request, WorkspaceRequest::Mutate(_)) {
                assert!(change_request.is_none(), "one change runs at a time");
                change_request = Some(request);
            } else {
                let _ = session.apply_workspace_result(request.run());
            }
        }
        // A tree change and a save never run at once.
        if matches!(
            session.files.activity.pending(),
            Some(PendingFile::TreeChange { .. })
        ) {
            if !session.files.waiting.writes.is_empty() {
                reached.insert(Reached::SaveDuringTreeChange);
            }
        } else {
            assert!(
                session.sidebar.tree.pending_mutation().is_none(),
                "a change lost its operation"
            );
        }
        if matches!(
            session.files.waiting.blocking,
            Some(BlockingFile::TreeChange { .. })
        ) && matches!(
            session.files.activity.pending(),
            Some(PendingFile::Save { .. })
        ) {
            reached.insert(Reached::TreeChangeDuringSave);
        }
        let mut paths = BTreeSet::new();
        for id in session.buffers().ids() {
            if let Some(path) = session.buffers().get(id).and_then(FileBuffer::path) {
                assert!(paths.insert(path), "two buffers hold one path");
            }
        }
        while session.take_event().is_some() {}
        if session.run_state() == RunState::Finished {
            break;
        }
        assert_positions_inside(&session, reached);
        if !session.area().is_empty() {
            let _ = draw(&session);
        }
    }
}

/// Runs the seeds `1..=seeds`, replays one of them, and checks that the set
/// reached every state.
fn run_seeds(seeds: u64) {
    let mut reached = BTreeSet::new();
    for seed in 1..=seeds {
        let mut trace = Vec::new();
        let outcome = catch_unwind(AssertUnwindSafe(|| run(seed, &mut trace, &mut reached)));
        assert!(
            outcome.is_ok(),
            "seed {seed} failed after these inputs:\n{}",
            trace.join("\n")
        );
    }
    // One seed replays the same inputs.
    let replay = || {
        let mut trace = Vec::new();
        run(1, &mut trace, &mut BTreeSet::new());
        trace
    };
    assert_eq!(replay(), replay());
    assert_eq!(
        reached,
        BTreeSet::from([
            Reached::ReloadedText,
            Reached::FormattedText,
            Reached::AnsweredClipboard,
            Reached::TwoWindowsOfOneBuffer,
            Reached::HiddenWindow,
            Reached::Drag,
            Reached::StoppedFileWork,
            Reached::StoppedFormat,
            Reached::SaveDuringTreeChange,
            Reached::TreeChangeDuringSave,
        ]),
        "the seeds reach every state that this test exists for"
    );
}

#[test]
fn the_first_random_sessions_keep_every_position_inside_its_text() {
    run_seeds(SEQUENCES_NORMAL);
}

#[test]
#[ignore = "takes about 7 minutes in a debug build"]
fn all_random_sessions_keep_every_position_inside_its_text() {
    run_seeds(SEQUENCES);
}
