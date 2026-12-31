use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crossterm::event::{
    Event as CrosstermEvent, KeyCode as CrosstermKeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use futures_util::stream;

use kvim_keymap::{KeyCode, PASTE_BYTES_MAX};

use super::*;

fn source(
    events: Vec<CrosstermEvent>,
) -> EventSource<impl Stream<Item = io::Result<CrosstermEvent>> + Unpin> {
    EventSource::new(stream::iter(events.into_iter().map(Ok)))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> CrosstermEvent {
    CrosstermEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })
}

#[derive(Clone)]
struct WakeOnceSender {
    state: Arc<Mutex<WakeOnceState>>,
}

struct WakeOnceStream {
    state: Arc<Mutex<WakeOnceState>>,
}

#[derive(Default)]
struct WakeOnceState {
    events: VecDeque<io::Result<CrosstermEvent>>,
    wake_active: bool,
    waker: Option<Waker>,
}

impl WakeOnceStream {
    fn new(event: CrosstermEvent) -> (Self, WakeOnceSender) {
        let state = Arc::new(Mutex::new(WakeOnceState {
            events: VecDeque::from([Ok(event)]),
            ..WakeOnceState::default()
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            WakeOnceSender { state },
        )
    }
}

impl Stream for WakeOnceStream {
    type Item = io::Result<CrosstermEvent>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut state = self
            .state
            .lock()
            .expect("the test stream lock is available");
        if let Some(event) = state.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if !state.wake_active {
            state.wake_active = true;
            state.waker = Some(context.waker().clone());
        }
        Poll::Pending
    }
}

impl WakeOnceSender {
    fn send(&self, events: impl IntoIterator<Item = CrosstermEvent>) {
        let waker = {
            let mut state = self
                .state
                .lock()
                .expect("the test stream lock is available");
            state.events.extend(events.into_iter().map(Ok));
            state.wake_active = false;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[tokio::test]
async fn the_source_skips_shift_modified_pointer_input() {
    let key = KeyEvent::new(CrosstermKeyCode::Esc, KeyModifiers::NONE);
    let mut source = source(vec![
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            2,
            KeyModifiers::SHIFT,
        ),
        CrosstermEvent::Key(key),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
}

#[tokio::test]
async fn the_source_normalizes_pointer_actions_without_crossterm_values() {
    let mut source = source(vec![
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            4,
            2,
            KeyModifiers::CONTROL,
        ),
        mouse(
            MouseEventKind::Up(MouseButton::Right),
            5,
            3,
            KeyModifiers::ALT,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Middle),
            6,
            4,
            KeyModifiers::SUPER,
        ),
    ]);

    let press = source.next_event().await;
    let release = source.next_event().await;
    let drag = source.next_event().await;

    assert!(matches!(
        press,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.modifiers().control()
                && event.action() == PointerAction::Press(PointerButton::Left)
    ));
    assert!(matches!(
        release,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Release(PointerButton::Right)
                && event.modifiers().alt()
    ));
    assert!(matches!(
        drag,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Drag(PointerButton::Middle)
                && event.modifiers().super_key()
    ));
}

#[tokio::test]
async fn a_pending_coalescing_probe_keeps_the_event_task_wakeable() {
    let (stream, sender) =
        WakeOnceStream::new(mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE));
    let mut source = EventSource::new(stream);

    tokio::time::timeout(Duration::from_millis(250), async {
        assert!(matches!(
            source.next_event().await,
            Some(Ok(TerminalEvent::Pointer(event)))
                if matches!(event.action(), PointerAction::Wheel(_))
        ));

        tokio::spawn(async move {
            tokio::task::yield_now().await;
            sender.send([
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    4,
                    2,
                    KeyModifiers::NONE,
                ),
                mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    5,
                    3,
                    KeyModifiers::NONE,
                ),
                mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    5,
                    3,
                    KeyModifiers::NONE,
                ),
            ]);
        });

        for expected in [
            PointerAction::Press(PointerButton::Left),
            PointerAction::Drag(PointerButton::Left),
            PointerAction::Release(PointerButton::Left),
        ] {
            assert!(matches!(
                source.next_event().await,
                Some(Ok(TerminalEvent::Pointer(event))) if event.action() == expected
            ));
        }
    })
    .await
    .expect("pointer input wakes the task after an empty coalescing probe");
}

#[tokio::test]
async fn the_source_coalesces_immediately_ready_consecutive_wheel_events() {
    let mut source = source(vec![
        mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE),
        mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE),
        mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE),
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            5,
            2,
            KeyModifiers::NONE,
        ),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.action()
                    == PointerAction::Wheel(
                        PointerWheel::new(PointerWheelDirection::Down, 3)
                            .expect("three ticks are within the coalescing bound"),
                    )
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Press(PointerButton::Left)
    ));
}

#[test]
fn pointer_wheel_rejects_only_a_zero_tick_count() {
    assert_eq!(
        PointerWheel::new(PointerWheelDirection::Up, 0),
        Err(PointerWheelError::ZeroTicks)
    );
    // The tick type is the only upper bound.
    assert_eq!(
        PointerWheel::new(PointerWheelDirection::Up, u8::MAX).map(PointerWheel::ticks),
        Ok(u8::MAX)
    );
}

#[tokio::test]
async fn the_source_coalesces_wheel_events_at_changing_positions() {
    let mut source = source(vec![
        mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE),
        mouse(MouseEventKind::ScrollDown, 5, 2, KeyModifiers::NONE),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(5, 2)
                && event.action()
                    == PointerAction::Wheel(
                        PointerWheel::new(PointerWheelDirection::Down, 2)
                            .expect("two ticks are within the coalescing bound"),
                    )
    ));
}

#[tokio::test]
async fn the_source_coalesces_compatible_motion_to_the_latest_position() {
    let mut source = source(vec![
        mouse(MouseEventKind::Moved, 4, 2, KeyModifiers::CONTROL),
        mouse(MouseEventKind::Moved, 6, 3, KeyModifiers::CONTROL),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(6, 3)
                && event.modifiers() == PointerModifiers::new(true, false, false)
                && event.action() == PointerAction::Motion
    ));
}

#[tokio::test]
async fn the_source_coalesces_compatible_drag_to_the_latest_position() {
    let mut source = source(vec![
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            2,
            KeyModifiers::CONTROL,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            6,
            3,
            KeyModifiers::CONTROL,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            9,
            5,
            KeyModifiers::CONTROL,
        ),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(9, 5)
                && event.modifiers() == PointerModifiers::new(true, false, false)
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
    assert!(source.next_event().await.is_none());
}

#[tokio::test]
async fn the_source_keeps_a_drag_button_transition_pending() {
    let mut source = source(vec![
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            2,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Right),
            6,
            3,
            KeyModifiers::NONE,
        ),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(6, 3)
                && event.action() == PointerAction::Drag(PointerButton::Right)
    ));
}

#[tokio::test]
async fn the_source_keeps_a_drag_modifier_transition_pending() {
    let mut source = source(vec![
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            2,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            6,
            3,
            KeyModifiers::CONTROL,
        ),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.modifiers() == PointerModifiers::default()
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(6, 3)
                && event.modifiers() == PointerModifiers::new(true, false, false)
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
}

// A press and a release carry the anchor that a selection is measured from, so
// a drag must never merge across one.
#[tokio::test]
async fn the_source_stops_drag_coalescing_at_a_press_or_release() {
    let mut source = source(vec![
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            4,
            2,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Up(MouseButton::Left),
            4,
            2,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            4,
            2,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            6,
            3,
            KeyModifiers::NONE,
        ),
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            7,
            4,
            KeyModifiers::NONE,
        ),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Release(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Press(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(7, 4)
                && event.action() == PointerAction::Drag(PointerButton::Left)
    ));
}

#[tokio::test]
async fn the_source_keeps_a_motion_modifier_transition_pending() {
    let mut source = source(vec![
        mouse(MouseEventKind::Moved, 4, 2, KeyModifiers::NONE),
        mouse(MouseEventKind::Moved, 6, 3, KeyModifiers::CONTROL),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(4, 2)
                && event.modifiers() == PointerModifiers::default()
                && event.action() == PointerAction::Motion
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.position() == CellPosition::new(6, 3)
                && event.modifiers() == PointerModifiers::new(true, false, false)
                && event.action() == PointerAction::Motion
    ));
}

#[tokio::test]
async fn the_source_keeps_the_first_nonmatching_event_pending() {
    let mut source = source(vec![
        mouse(MouseEventKind::Moved, 4, 2, KeyModifiers::NONE),
        CrosstermEvent::Resize(120, 40),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(_)))
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Resize {
            columns: 120,
            rows: 40
        }))
    ));
}

#[tokio::test]
async fn the_source_stops_wheel_coalescing_at_the_end_of_the_tick_type() {
    let mut events = Vec::with_capacity(usize::from(u8::MAX) + 1);
    for _ in 0..=u8::MAX {
        events.push(mouse(MouseEventKind::ScrollUp, 0, 0, KeyModifiers::NONE));
    }
    let mut source = source(events);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action()
                == PointerAction::Wheel(
                    PointerWheel::new(PointerWheelDirection::Up, u8::MAX)
                        .expect("the count is not zero"),
                )
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action()
                == PointerAction::Wheel(
                    PointerWheel::new(PointerWheelDirection::Up, 1)
                        .expect("the count is not zero"),
                )
    ));
}

#[tokio::test]
async fn sustained_wheel_input_loses_no_tick_and_preserves_following_input() {
    let ticks = 3 * usize::from(u8::MAX);
    let mut events = Vec::with_capacity(ticks + 2);
    events.extend((0..ticks).map(|_| mouse(MouseEventKind::ScrollDown, 4, 2, KeyModifiers::NONE)));
    events.push(mouse(
        MouseEventKind::Up(MouseButton::Left),
        5,
        3,
        KeyModifiers::NONE,
    ));
    events.push(CrosstermEvent::Key(KeyEvent::new(
        CrosstermKeyCode::Esc,
        KeyModifiers::NONE,
    )));
    let mut source = source(events);

    for _ in 0..3 {
        assert!(matches!(
            source.next_event().await,
            Some(Ok(TerminalEvent::Pointer(event)))
                if event.action()
                    == PointerAction::Wheel(
                        PointerWheel::new(PointerWheelDirection::Down, u8::MAX)
                            .expect("the count is not zero"),
                    )
        ));
    }
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Pointer(event)))
            if event.action() == PointerAction::Release(PointerButton::Left)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
}

#[tokio::test]
async fn a_rejected_key_reaches_the_editor_as_unsupported_input() {
    let rejected = KeyEvent::new(
        CrosstermKeyCode::Char('d'),
        KeyModifiers::SUPER | KeyModifiers::CONTROL,
    );
    let mut source = source(vec![CrosstermEvent::Key(rejected)]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Unsupported))
    ));
}

#[tokio::test]
async fn a_paste_block_above_the_bound_reaches_the_editor_as_unsupported_input() {
    let mut source = source(vec![CrosstermEvent::Paste("x".repeat(PASTE_BYTES_MAX + 1))]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Unsupported))
    ));
}

#[tokio::test]
async fn the_source_skips_key_releases_and_empty_paste_blocks() {
    let released = KeyEvent::new_with_kind(
        CrosstermKeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    let key = KeyEvent::new(CrosstermKeyCode::Esc, KeyModifiers::NONE);
    let mut source = source(vec![
        CrosstermEvent::Paste(String::new()),
        CrosstermEvent::Key(released),
        CrosstermEvent::Key(key),
    ]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
}

#[tokio::test]
async fn the_source_ends_with_the_stream() {
    let mut source = source(Vec::new());
    assert!(source.next_event().await.is_none());
}

/// The count of Shift-motion reports that ended the editor (WS-12).
const SKIPPED_EVENTS: usize = 768;

fn shift_motions() -> Vec<CrosstermEvent> {
    (0..SKIPPED_EVENTS)
        .map(|_| mouse(MouseEventKind::Moved, 1, 1, KeyModifiers::SHIFT))
        .collect()
}

fn escape() -> CrosstermEvent {
    CrosstermEvent::Key(KeyEvent::new(CrosstermKeyCode::Esc, KeyModifiers::NONE))
}

#[tokio::test]
async fn any_number_of_skipped_events_is_no_failure() {
    let mut events = shift_motions();
    events.push(escape());
    let mut source = source(events);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
    assert!(source.next_event().await.is_none());
}

#[tokio::test]
async fn a_skipped_event_yields_to_the_other_arms_of_a_select() {
    let mut source = source(shift_motions());
    let mut read = pin!(source.next_event());

    let first_poll = poll_fn(|context| Poll::Ready(read.as_mut().poll(context).is_pending())).await;

    assert!(
        first_poll,
        "a read that holds the task through every skipped event starves a termination signal"
    );
    assert!(read.await.is_none(), "the read continues after its yield");
}

#[tokio::test]
async fn a_ready_read_finds_the_key_behind_skipped_events() {
    let mut events = shift_motions();
    events.push(escape());
    let mut source = source(events);

    assert!(matches!(
        source.ready_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
}

#[tokio::test]
async fn the_source_reports_a_stream_failure() {
    let failure = io::Error::other("terminal read failed");
    let mut source = EventSource::new(stream::iter(vec![Err(failure)]));
    assert!(matches!(
        source.next_event().await,
        Some(Err(TerminalError::Read(_)))
    ));
}

#[tokio::test]
async fn a_ready_read_takes_a_waiting_event_and_keeps_the_task_wakeable() {
    let key = |value| {
        CrosstermEvent::Key(KeyEvent::new(
            CrosstermKeyCode::Char(value),
            KeyModifiers::NONE,
        ))
    };
    let (stream, sender) = WakeOnceStream::new(key('a'));
    let mut source = EventSource::new(stream);

    assert!(matches!(
        source.ready_event().await,
        Some(Ok(TerminalEvent::Key(_)))
    ));
    assert!(source.ready_event().await.is_none(), "no event waits");

    tokio::spawn(async move {
        tokio::task::yield_now().await;
        sender.send([key('b')]);
    });
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(_)))
    ));
}

#[tokio::test]
async fn an_escape_byte_before_a_key_is_escape_and_then_the_key() {
    // One read of `ESC j` reaches crossterm as `Alt-j`.
    let mut source = source(vec![CrosstermEvent::Key(KeyEvent::new(
        CrosstermKeyCode::Char('j'),
        KeyModifiers::ALT,
    ))]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Esc)
    ));
    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::plain(KeyCode::Char('j'))
    ));
    assert!(source.next_event().await.is_none());
}

#[tokio::test]
async fn an_alt_key_that_folds_onto_a_chord_keeps_its_meaning() {
    let mut source = source(vec![CrosstermEvent::Key(KeyEvent::new(
        CrosstermKeyCode::Left,
        KeyModifiers::ALT,
    ))]);

    assert!(matches!(
        source.next_event().await,
        Some(Ok(TerminalEvent::Key(key))) if key == Key::ctrl(KeyCode::Left)
    ));
    assert!(source.next_event().await.is_none());
}

#[test]
fn a_gained_focus_is_an_event_and_a_lost_focus_is_skipped() {
    assert_eq!(
        TerminalEvent::from_crossterm(CrosstermEvent::FocusGained),
        Ok(TerminalEvent::FocusGained)
    );
    assert_eq!(
        TerminalEvent::from_crossterm(CrosstermEvent::FocusLost),
        Err(EventRejection::Focus)
    );
}
