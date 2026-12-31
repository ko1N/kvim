use std::cell::RefCell;
use std::future;
use std::rc::Rc;
use std::sync::Mutex;

use futures_util::FutureExt;

use super::*;
use crate::{TerminationSignal, TerminationSource};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ControlStep {
    Setup,
    Restore,
    Shape(CursorShape),
    SetupAfterPanicRestore,
    HookInstalled,
    HookRemoved,
}

#[derive(Default)]
struct FakeControl {
    log: Rc<RefCell<Vec<ControlStep>>>,
    setup_fails: bool,
    restore_fails: bool,
}

impl FakeControl {
    fn new(log: &Rc<RefCell<Vec<ControlStep>>>) -> Self {
        Self {
            log: Rc::clone(log),
            setup_fails: false,
            restore_fails: false,
        }
    }

    fn record(&self, step: ControlStep, fails: bool) -> io::Result<()> {
        self.log.borrow_mut().push(step);
        if fails {
            return Err(io::Error::other("the terminal step failed"));
        }
        Ok(())
    }
}

impl TerminalControl for FakeControl {
    fn setup(&mut self) -> io::Result<()> {
        self.record(ControlStep::Setup, self.setup_fails)
    }

    fn restore(&mut self) -> io::Result<()> {
        self.record(ControlStep::Restore, self.restore_fails)
    }

    fn set_cursor_shape(&mut self, shape: CursorShape) -> io::Result<()> {
        self.record(ControlStep::Shape(shape), false)
    }

    fn install_panic_hook(&mut self) {
        let _ = self.record(ControlStep::HookInstalled, false);
    }

    fn remove_panic_hook(&mut self) {
        let _ = self.record(ControlStep::HookRemoved, false);
    }

    fn setup_after_panic_restore(&mut self) -> io::Result<()> {
        self.record(ControlStep::SetupAfterPanicRestore, self.setup_fails)
    }
}

/// Serializes the tests that replace the panic hook of the test process.
///
/// The hook is one value of the process, so two such tests at once would
/// remove the hook of each other.
static PROCESS_HOOK: Mutex<()> = Mutex::new(());

fn steps(log: &Rc<RefCell<Vec<ControlStep>>>) -> Vec<ControlStep> {
    log.borrow().clone()
}

#[test]
fn a_failed_setup_leaves_no_session() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut control = FakeControl::new(&log);
    control.setup_fails = true;

    let session = TerminalSession::enter(control);

    assert!(session.is_err());
    assert_eq!(steps(&log), vec![ControlStep::Setup]);
}

#[test]
fn drop_restores_an_active_session_once() {
    let log = Rc::new(RefCell::new(Vec::new()));

    drop(TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds"));

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ]
    );
}

#[test]
fn suspend_and_resume_apply_each_step_once() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");

    session.suspend().expect("restore succeeds");
    session
        .suspend()
        .expect("a repeated suspend performs no work");
    session.resume().expect("setup succeeds");
    session
        .resume()
        .expect("a repeated resume performs no work");

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
            ControlStep::Setup,
            ControlStep::HookInstalled,
        ],
        "the hook exists exactly while the terminal holds the setup steps"
    );
}

#[test]
fn drop_after_a_suspend_does_not_restore_again() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");

    session.suspend().expect("restore succeeds");
    drop(session);

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ]
    );
}

#[test]
fn an_explicit_restore_replaces_the_drop_safety_net() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");

    session.restore().expect("restore succeeds");

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ]
    );
}

#[test]
fn a_second_restore_of_a_suspended_session_is_harmless() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");

    session.suspend().expect("restore succeeds");
    session
        .restore()
        .expect("a repeated restore performs no work");

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ],
        "a restored terminal must not receive the steps a second time"
    );
}

#[test]
fn a_failed_suspend_keeps_the_session_active_for_drop() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut control = FakeControl::new(&log);
    control.restore_fails = true;
    let mut session = TerminalSession::enter(control).expect("setup succeeds");

    session.suspend().expect_err("the restore step fails");
    drop(session);

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ],
        "an active session must retry the restore while it drops, and it keeps the hook until one restore succeeds"
    );
}

#[test]
fn a_failed_resume_keeps_the_session_suspended() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");
    session.suspend().expect("restore succeeds");
    session.control.setup_fails = true;

    session.resume().expect_err("the setup step fails");
    drop(session);

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
            ControlStep::Setup,
        ],
        "a suspended session must not restore an unchanged terminal"
    );
}

#[tokio::test]
async fn a_termination_signal_leaves_the_loop_and_restores_the_terminal() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let session = TerminalSession::enter(FakeControl::new(&log)).expect("setup succeeds");
    let (requests, mut terminations) = TerminationSource::channel();
    requests
        .send(TerminationSignal::Terminate)
        .await
        .expect("the source holds its receiver");

    // The editor waits for a terminal event and a termination request
    // together. The request must end the wait, so the loop leaves and the
    // caller restores exactly as it does after the last window closes.
    let terminated = tokio::select! {
        () = future::pending::<()>() => false,
        _ = terminations.recv() => true,
    };
    assert!(terminated, "a termination request must end the event wait");
    session.restore().expect("restore succeeds");

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ],
        "a terminated editor must never leave the terminal in raw mode"
    );
}

#[test]
fn restore_steps_disable_mouse_capture_before_alternate_screen_teardown() {
    assert_eq!(
        RestoreStep::ALL,
        [
            RestoreStep::CursorShape,
            RestoreStep::KeyboardEnhancement,
            RestoreStep::BracketedPaste,
            RestoreStep::FocusReporting,
            RestoreStep::MouseCapture,
            RestoreStep::AlternateScreen,
            RestoreStep::RawMode,
        ],
        "every restore path uses this ordered step model"
    );
}

#[test]
fn the_panic_hook_writes_the_steps_of_a_complete_restore() {
    let mut control = CrosstermControl::new();
    control.completed = [true; RestoreStep::COUNT];

    assert_eq!(
        control.pending_steps(),
        PANIC_RESTORE_STEPS.to_vec(),
        "the hook must return the terminal exactly as an ordinary restore does"
    );
    // The drop of this control must write nothing to the terminal of the test.
    control.completed = [false; RestoreStep::COUNT];
}

#[test]
fn a_restored_control_writes_no_step_again() {
    let control = CrosstermControl::new();

    assert!(
        control.pending_steps().is_empty(),
        "a control that applied no setup step restores nothing"
    );
}

#[test]
fn the_hook_record_installs_once_and_removes_repeatably() {
    // The hook of this test writes nothing, so the process terminal stays
    // unchanged while the record drives its own state.
    let _hook = PROCESS_HOOK.lock().expect("no test panics under the lock");
    let mut record = PanicRestore::default();
    assert!(!record.is_installed());

    let damage = TerminalDamage::new();
    record.install(|| {}, &damage);
    assert!(record.is_installed());
    record.install(|| {}, &damage);
    assert!(
        record.is_installed(),
        "a second install must not chain the hook onto itself"
    );

    record.remove();
    assert!(!record.is_installed());
    record.remove();
    assert!(!record.is_installed(), "a second remove performs no work");
}

#[test]
fn the_setup_order_is_the_reverse_of_the_restore_order() {
    let mut reversed = RestoreStep::ALL;
    reversed.reverse();

    assert_eq!(
        SETUP_STEPS, reversed,
        "a step that is set up later must be restored earlier"
    );
}

#[test]
fn the_keyboard_flags_belong_to_the_alternate_screen() {
    let place = |steps: &[RestoreStep], step| {
        steps
            .iter()
            .position(|candidate| *candidate == step)
            .expect("each order holds every step")
    };

    assert!(
        place(&SETUP_STEPS, RestoreStep::AlternateScreen)
            < place(&SETUP_STEPS, RestoreStep::KeyboardEnhancement),
        "a push before the alternate screen sets the flags of the shell screen"
    );
    assert!(
        place(&RestoreStep::ALL, RestoreStep::KeyboardEnhancement)
            < place(&RestoreStep::ALL, RestoreStep::AlternateScreen),
        "a pop after the leave removes the flags of the shell screen"
    );
}

#[tokio::test]
async fn a_panic_of_another_thread_reports_the_restore_to_the_live_editor() {
    // The hook of this test writes nothing to the process terminal.
    let _hook = PROCESS_HOOK.lock().expect("no test panics under the lock");
    let damage = TerminalDamage::new();
    let mut record = PanicRestore::default();
    record.install(|| {}, &damage);

    let worker = thread::spawn(|| panic!("a worker fails"));
    assert!(worker.join().is_err());
    record.remove();

    assert!(
        damage.recv().now_or_never().is_some(),
        "the editor that still runs must learn that its terminal is restored"
    );
    assert!(
        damage.recv().now_or_never().is_none(),
        "one panic is one report"
    );
}

#[test]
fn a_repair_applies_the_setup_again_and_keeps_the_session_active() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");

    session.repair().expect("the setup succeeds again");
    drop(session);

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Setup,
            ControlStep::HookInstalled,
            ControlStep::SetupAfterPanicRestore,
            ControlStep::Restore,
            ControlStep::HookRemoved,
        ]
    );
}

#[test]
fn a_repair_of_a_suspended_session_waits_for_the_resume() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");
    session.suspend().expect("the restore succeeds");
    log.borrow_mut().clear();

    session
        .repair()
        .expect("a suspended session needs no repair");

    assert_eq!(steps(&log), Vec::new());
}

#[test]
fn a_failed_repair_leaves_the_session_suspended() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");
    session.control.setup_fails = true;
    log.borrow_mut().clear();

    assert!(session.repair().is_err());
    drop(session);

    assert_eq!(
        steps(&log),
        vec![
            ControlStep::SetupAfterPanicRestore,
            ControlStep::HookRemoved
        ],
        "the control undid its own steps, so no restore runs again"
    );
}

#[test]
fn a_stop_runs_between_the_restore_and_the_setup() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");
    log.borrow_mut().clear();
    let mut stopped_after = None;

    session
        .stop_with(|| {
            stopped_after = Some(steps(&log));
            Ok(())
        })
        .expect("the restore and the setup succeed");

    assert_eq!(
        stopped_after,
        Some(vec![ControlStep::Restore, ControlStep::HookRemoved]),
        "the shell must get a restored terminal while the editor is stopped"
    );
    assert_eq!(
        steps(&log),
        vec![
            ControlStep::Restore,
            ControlStep::HookRemoved,
            ControlStep::Setup,
            ControlStep::HookInstalled,
        ]
    );
}

#[test]
fn a_failed_restore_stops_nothing() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");
    session.control.restore_fails = true;
    let mut stopped = false;

    let outcome = session.stop_with(|| {
        stopped = true;
        Ok(())
    });

    assert!(outcome.is_err());
    assert!(!stopped, "a stop would leave the shell in raw mode");
}

#[test]
fn a_stop_that_fails_still_sets_the_terminal_up_again() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut session = TerminalSession::enter(FakeControl::new(&log)).expect("the setup succeeds");
    log.borrow_mut().clear();

    session
        .stop_with(|| Err(io::Error::other("the stop failed")))
        .expect("the editor keeps running");

    assert_eq!(steps(&log).last(), Some(&ControlStep::HookInstalled));
}
