//! Session tests for the commands that reach text that is not resident.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use kvim_core::PAGE_BYTES;
use kvim_input::Mode;
use kvim_terminal::{Key, KeyCode, TerminalEvent};
use kvim_workspace::temp::TempDir;

use super::*;
use crate::session::WAIT_NOTICE_DELAY;
use crate::session::test_support::*;

/// The lines between the two brackets of [`far_file`].
const FAR_LINES: usize = 4 * PAGE_BYTES / 10;

/// Opens a file of far more than one page: an open bracket, many lines, and
/// its partner on the last line.
fn far_file() -> (TempDir, Session) {
    let mut text = String::from("call(\n");
    for line in 0..FAR_LINES {
        text.push_str(&format!("{line:09}\n"));
    }
    text.push_str("needle)\n");
    opened("far.txt", &text)
}

/// Runs the far command that waits, as the worker and the event loop do.
fn run_far(session: &mut Session) -> Redraw {
    let job = session
        .take_far_command_job()
        .expect("a far command waits for its worker");
    session.apply_far_command_result(job.run(&CancellationToken::new()))
}

fn cursor_line(session: &Session) -> usize {
    session.cursor().line().get()
}

fn last_line(session: &Session) -> usize {
    session.buffer().line_count() - 1
}

#[test]
fn a_command_inside_the_resident_text_stays_on_the_loop() {
    let (_directory, mut session) = far_file();

    type_keys(&mut session, "3jdd");

    assert!(session.take_far_command_job().is_none());
    assert_eq!(cursor_line(&session), 3);
    assert!(session.buffer().is_modified());
    assert!(
        session
            .buffer()
            .is_resident(0..session.buffer().line_count()),
        "the text of a buffer keeps no pin after a command"
    );
}

#[test]
fn a_pair_jump_to_a_far_partner_runs_on_a_worker() {
    let (_directory, mut session) = far_file();

    press(&mut session, '%');
    assert_eq!(cursor_line(&session), 0, "the loop moved nothing");

    assert_eq!(run_far(&mut session), Redraw::Needed);
    assert_eq!(cursor_line(&session), last_line(&session));
    assert_eq!(session.cursor().column().get(), "needle".len());
    assert!(session.take_far_command_job().is_none());
}

#[test]
fn a_text_object_with_a_far_delimiter_runs_on_a_worker() {
    let (_directory, mut session) = far_file();
    type_keys(&mut session, "$");

    type_keys(&mut session, "di(");
    assert_eq!(session.buffer().line_count(), FAR_LINES + 2);

    let _ = run_far(&mut session);
    assert_eq!(session.buffer().to_string(), "call()\n");
    assert!(session.take_far_command_job().is_none());

    // One undo brings the complete text back, so the command applied once.
    press(&mut session, 'u');
    assert_eq!(session.buffer().line_count(), FAR_LINES + 2);
}

#[test]
fn a_counted_motion_to_a_far_line_runs_on_a_worker() {
    let (_directory, mut session) = far_file();

    type_keys(&mut session, "90000j");
    assert_eq!(cursor_line(&session), 0);

    let _ = run_far(&mut session);
    assert_eq!(cursor_line(&session), last_line(&session));
}

#[test]
fn a_search_and_its_repeat_over_far_text_run_on_a_worker() {
    let (_directory, mut session) = far_file();

    type_keys(&mut session, "/needle");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(cursor_line(&session), 0);
    let _ = run_far(&mut session);
    assert_eq!(cursor_line(&session), last_line(&session));

    // The way back is far as well. The repeat then wraps to the same match,
    // past every line of the text.
    type_keys(&mut session, "gg");
    let _ = run_far(&mut session);
    assert_eq!(cursor_line(&session), 0);
    press(&mut session, 'n');
    let _ = run_far(&mut session);
    assert_eq!(cursor_line(&session), last_line(&session));
}

#[test]
fn a_far_search_without_a_match_reports_it_after_the_worker() {
    let (_directory, mut session) = far_file();

    type_keys(&mut session, "/absent");
    press_code(&mut session, KeyCode::Enter);
    assert_eq!(message(&session), "");

    let _ = run_far(&mut session);
    assert_eq!(message(&session), "no match");
    assert_eq!(cursor_line(&session), 0);
}

#[test]
fn later_input_waits_for_the_far_command() {
    let (_directory, mut session) = far_file();

    press(&mut session, 'G');
    type_an_edit(&mut session);
    assert!(!session.buffer().is_modified(), "the insert waits");
    assert_eq!(cursor_line(&session), 0);

    let _ = run_far(&mut session);
    run_held(&mut session);

    // The held keys typed in front of the last line.
    assert_eq!(cursor_line(&session), last_line(&session));
    let last = session
        .buffer()
        .line_index(last_line(&session))
        .expect("the line exists");
    assert_eq!(session.buffer().line_text(last).as_deref(), Ok("xneedle)"));
}

#[test]
fn ctrl_c_stops_the_far_command_and_drops_the_held_input() {
    let (_directory, mut session) = far_file();

    press(&mut session, 'G');
    type_an_edit(&mut session);
    let job = session
        .take_far_command_job()
        .expect("a far command waits for its worker");
    press_ctrl(&mut session, 'c');

    assert_eq!(message(&session), FAR_COMMAND_STOPPED_NOTE);
    assert_eq!(session.take_stopped_work(), [StoppedWork::FarCommand]);

    // The result of the stopped run arrives late and changes nothing.
    let late = session.apply_far_command_result(job.run(&CancellationToken::new()));
    assert_eq!(late, Redraw::Skipped);
    run_held(&mut session);
    assert_eq!(cursor_line(&session), 0);
    assert!(!session.buffer().is_modified());

    // The next keys act at once.
    type_an_edit(&mut session);
    assert!(session.buffer().is_modified());
}

#[test]
fn the_wait_notice_names_the_far_command() {
    let (_directory, mut session) = far_file();

    press(&mut session, 'G');
    let _ = session.tick(Duration::ZERO);
    assert_eq!(message(&session), "");

    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(
        message(&session),
        "running move-last-line over text that is not loaded; Ctrl-C stops it"
    );

    let _ = run_far(&mut session);
    let _ = session.tick(WAIT_NOTICE_DELAY);
    assert_eq!(message(&session), "");
}

#[test]
fn a_result_for_a_changed_state_runs_the_command_again() {
    let (_directory, mut session) = far_file();
    type_keys(&mut session, "$");
    type_keys(&mut session, "d%");
    let job = session
        .take_far_command_job()
        .expect("a far command waits for its worker");

    // The terminal changes its size while the worker runs.
    let _ = session.handle_event(
        TerminalEvent::Resize {
            columns: 70,
            rows: 30,
        },
        Duration::ZERO,
    );
    let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
    assert_eq!(
        session.buffer().line_count(),
        FAR_LINES + 2,
        "the result of the older state applies nothing"
    );

    let _ = run_far(&mut session);
    assert_eq!(session.buffer().to_string(), "call\n");
    assert!(session.take_far_command_job().is_none());
    press(&mut session, 'u');
    assert_eq!(session.buffer().line_count(), FAR_LINES + 2);
}

#[test]
fn a_far_command_in_visual_mode_keeps_the_selection() {
    let (_directory, mut session) = far_file();

    type_keys(&mut session, "vG");
    let _ = run_far(&mut session);

    assert_eq!(session.mode(), Mode::Visual);
    assert_eq!(cursor_line(&session), last_line(&session));
    assert!(session.selection().is_some());
}

/// SplitMix64, which has a fixed algorithm, so a seed replays its run.
struct Generator(u64);

impl Generator {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((value ^ (value >> 31)) % bound as u64) as usize
    }
}

/// When the worker of one random run answers.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Worker {
    /// Before the next key.
    AtOnce,
    /// After a random number of later keys, which wait meanwhile.
    Late,
}

/// The keys of the random run. Each entry is one command or one short edit.
const KEYS: &[&str] = &[
    "G",
    "gg",
    "j",
    "k",
    "w",
    "b",
    "$",
    "0",
    "%",
    "n",
    "N",
    "D",
    "dd",
    "yy",
    "p",
    "u",
    "5000j",
    "5000k",
    "9000G",
    "di(",
    "d%",
    "yi(",
    "v",
    "V",
    "\u{1b}",
    "ia\u{1b}",
    "o(b)\u{1b}",
    "/needle\n",
    "/0000\n",
    "J",
    "~",
    ".",
    "u",
    "3dd",
];

/// The number of seeds of the random run.
///
/// Anchor: the eight fixed seeds send at least three commands each to the
/// worker, which the test asserts (D-022).
const RANDOM_SEEDS: u64 = 8;
/// The number of key groups of one seed, from the same run.
const RANDOM_STEPS: usize = 40;

/// Runs one seed and returns the text, the cursor, and the count of commands
/// that left the event loop.
fn random_run(seed: u64, worker: Worker) -> (String, (usize, usize), usize) {
    let (_directory, mut session) = far_file();
    let mut random = Generator(seed);
    // The keys of a seed are the same for both workers.
    let mut timing = Generator(!seed);
    let mut waiting = None;
    let mut far = 0;
    for _ in 0..RANDOM_STEPS {
        for value in KEYS[random.below(KEYS.len())].chars() {
            let key = match value {
                '\u{1b}' => Key::plain(KeyCode::Esc),
                '\n' => Key::plain(KeyCode::Enter),
                value => Key::plain(KeyCode::Char(value)),
            };
            let _ = session.handle_event(TerminalEvent::Key(key), Duration::ZERO);
            // The event loop drains the outbox and then runs the held input.
            loop {
                if waiting.is_none() {
                    waiting = session.take_far_command_job();
                    far += usize::from(waiting.is_some());
                }
                let answers = worker == Worker::AtOnce || timing.below(3) == 0;
                if answers && let Some(job) = waiting.take() {
                    let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
                }
                if !session.run_held_input() {
                    break;
                }
            }
            let text = session.buffer();
            let cursor = session.cursor();
            assert!(cursor.line().get() < text.line_count());
            assert!(text.is_resident(0..text.line_count()));
        }
        let _ = draw(&session);
    }
    // The worker answers the last command, and every held key runs.
    loop {
        if let Some(job) = waiting.take().or_else(|| session.take_far_command_job()) {
            far += 1;
            let _ = session.apply_far_command_result(job.run(&CancellationToken::new()));
            continue;
        }
        if !session.run_held_input() {
            break;
        }
    }
    let cursor = session.cursor();
    (
        session.buffer().to_string(),
        (cursor.line().get(), cursor.column().get()),
        far,
    )
}

#[test]
fn random_sessions_end_equal_whenever_the_worker_answers() {
    let mut far = 0;
    for seed in 1..=RANDOM_SEEDS {
        let at_once = random_run(seed, Worker::AtOnce);
        let late = random_run(seed, Worker::Late);
        assert_eq!(at_once.1, late.1, "seed {seed}: the cursors differ");
        assert!(at_once.0 == late.0, "seed {seed}: the texts differ");
        far += late.2;
    }
    assert!(
        far >= 3 * RANDOM_SEEDS as usize,
        "the seeds send commands to the worker: {far}"
    );
}
