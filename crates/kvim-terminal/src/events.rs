//! Normalized terminal events and the terminal event source.

use std::future::{Future, poll_fn};
use std::io;
use std::pin::{Pin, pin};
use std::task::Poll;

use crossterm::event::{
    Event as CrosstermEvent, EventStream, KeyModifiers, MouseButton as CrosstermMouseButton,
    MouseEvent, MouseEventKind,
};
use futures_util::stream::{Stream, StreamExt};

use kvim_keymap::{Key, KeyCode, PasteError, PasteText};
use thiserror::Error;

use super::TerminalError;
use crate::key::{KeyRejection, escape_prefixed, normalize_key_event};

pub use kvim_keymap::{
    CellPosition, PointerAction, PointerButton, PointerEvent, PointerModifiers, PointerWheel,
    PointerWheelDirection, PointerWheelError,
};

fn normalize_mouse(event: MouseEvent) -> Result<PointerEvent, EventRejection> {
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        return Err(EventRejection::MouseShift);
    }
    let action = match event.kind {
        MouseEventKind::Down(button) => PointerAction::Press(pointer_button(button)),
        MouseEventKind::Up(button) => PointerAction::Release(pointer_button(button)),
        MouseEventKind::Drag(button) => PointerAction::Drag(pointer_button(button)),
        MouseEventKind::Moved => PointerAction::Motion,
        MouseEventKind::ScrollUp => PointerAction::Wheel(pointer_wheel(PointerWheelDirection::Up)),
        MouseEventKind::ScrollDown => {
            PointerAction::Wheel(pointer_wheel(PointerWheelDirection::Down))
        }
        MouseEventKind::ScrollLeft => {
            PointerAction::Wheel(pointer_wheel(PointerWheelDirection::Left))
        }
        MouseEventKind::ScrollRight => {
            PointerAction::Wheel(pointer_wheel(PointerWheelDirection::Right))
        }
    };
    Ok(PointerEvent::new(
        CellPosition::new(event.column, event.row),
        PointerModifiers::new(
            event.modifiers.contains(KeyModifiers::CONTROL),
            event.modifiers.contains(KeyModifiers::ALT),
            event.modifiers.contains(KeyModifiers::SUPER),
        ),
        action,
    ))
}

fn pointer_wheel(direction: PointerWheelDirection) -> PointerWheel {
    PointerWheel::new(direction, 1).expect("one tick is not zero")
}

fn can_merge_pointer(left: PointerEvent, right: PointerEvent) -> bool {
    match (left.action(), right.action()) {
        (PointerAction::Motion, PointerAction::Motion) => left.modifiers() == right.modifiers(),
        // A drag reports the button it holds, and two buttons are two gestures.
        // Merging across them would report a position under the wrong button.
        (PointerAction::Drag(left_button), PointerAction::Drag(right_button)) => {
            left.modifiers() == right.modifiers() && left_button == right_button
        }
        (PointerAction::Wheel(left_wheel), PointerAction::Wheel(right_wheel)) => {
            left.modifiers() == right.modifiers()
                && left_wheel.direction() == right_wheel.direction()
                && left_wheel
                    .ticks()
                    .checked_add(right_wheel.ticks())
                    .is_some()
        }
        _ => false,
    }
}

fn merge_pointer(left: &mut PointerEvent, right: PointerEvent) {
    debug_assert!(
        can_merge_pointer(*left, right),
        "the event source merges only consecutive motions, consecutive drags of one button, or equal wheel directions"
    );
    match (left.action(), right.action()) {
        // A motion and a drag carry no accumulating quantity, so the newest
        // position replaces the intermediate ones.
        (PointerAction::Motion, PointerAction::Motion)
        | (PointerAction::Drag(_), PointerAction::Drag(_)) => *left = right,
        (PointerAction::Wheel(left_wheel), PointerAction::Wheel(right_wheel)) => {
            let wheel = PointerWheel::new(
                left_wheel.direction(),
                left_wheel.ticks() + right_wheel.ticks(),
            )
            .expect("can_merge_pointer keeps the sum inside the tick type");
            *left = PointerEvent::new(
                right.position(),
                left.modifiers(),
                PointerAction::Wheel(wheel),
            );
        }
        _ => unreachable!("can_merge_pointer validated the pointer action pair"),
    }
}

const fn pointer_button(button: CrosstermMouseButton) -> PointerButton {
    match button {
        CrosstermMouseButton::Left => PointerButton::Left,
        CrosstermMouseButton::Right => PointerButton::Right,
        CrosstermMouseButton::Middle => PointerButton::Middle,
    }
}

/// The reason that one crossterm event carries no normalized form.
///
/// The reason stays typed up to the event source, so a rejected modifier never
/// looks like a missing event.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum EventRejection {
    /// The key event carried no normalized key.
    #[error("the terminal key event carries no normalized key")]
    Key(#[from] KeyRejection),
    /// A focus event carries no normalized form because focus reporting is disabled.
    #[error("the terminal reported focus while focus reporting is disabled")]
    Focus,
    /// Shift-modified mouse input is reserved for native terminal selection.
    #[error("the terminal reported Shift-modified mouse input")]
    MouseShift,
    /// A bracketed paste carried no bounded, non-empty block.
    #[error("the terminal paste block carries no bounded input")]
    Paste(#[from] PasteError),
}

/// One normalized terminal event.
///
/// The event loop consumes these values. It never inspects a crossterm event.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TerminalEvent {
    /// A key press or a key repeat.
    Key(Key),
    /// One bounded bracketed-paste block.
    ///
    /// The block is one input, so the editor applies it as one edit
    /// transaction and one undo unit. See `docs/input-actions.md`.
    Paste(PasteText),
    /// One terminal-neutral pointer event.
    Pointer(PointerEvent),
    /// The terminal window changed size.
    Resize {
        /// The new terminal width in cells.
        columns: u16,
        /// The new terminal height in cells.
        rows: u16,
    },
    /// The terminal window gained the focus again.
    ///
    /// The editor checks its loaded files against the disk, as Neovim does.
    FocusGained,
    /// The terminal reported input that no binding accepts.
    ///
    /// A key with an unsupported modifier and a paste block above
    /// [`PASTE_BYTES_MAX`](kvim_keymap::PASTE_BYTES_MAX) both reach this
    /// event. The editor resets its pending grammar instead of running the
    /// binding of the unmodified key or inserting part of the block.
    Unsupported,
}

impl TerminalEvent {
    /// Normalizes one crossterm event.
    ///
    /// # Errors
    ///
    /// Returns [`EventRejection`] for a Shift-modified pointer event, for a
    /// paste block that carries no bounded input, and for every key event
    /// without a normalized key. [`EventSource`] turns rejections that still
    /// name input into [`TerminalEvent::Unsupported`].
    ///
    /// ```
    /// use crossterm::event::Event;
    /// use kvim_terminal::TerminalEvent;
    ///
    /// let resize = Event::Resize(120, 40);
    /// assert_eq!(
    ///     TerminalEvent::from_crossterm(resize),
    ///     Ok(TerminalEvent::Resize { columns: 120, rows: 40 }),
    /// );
    /// ```
    pub fn from_crossterm(event: CrosstermEvent) -> Result<Self, EventRejection> {
        match event {
            CrosstermEvent::Key(key) => Ok(Self::Key(normalize_key_event(key)?)),
            CrosstermEvent::Paste(text) => Ok(Self::Paste(PasteText::new(&text)?)),
            CrosstermEvent::Resize(columns, rows) => Ok(Self::Resize { columns, rows }),
            CrosstermEvent::FocusGained => Ok(Self::FocusGained),
            CrosstermEvent::FocusLost => Err(EventRejection::Focus),
            CrosstermEvent::Mouse(mouse) => Ok(Self::Pointer(normalize_mouse(mouse)?)),
        }
    }
}

/// A source of normalized terminal events.
///
/// The source is generic over the crossterm event stream, so a test drives
/// normalization without a terminal. [`EventSource::from_terminal`] supplies the
/// process terminal.
pub struct EventSource<S> {
    events: S,
    pending: Option<io::Result<CrosstermEvent>>,
}

impl EventSource<EventStream> {
    /// Reads events from the process terminal.
    ///
    /// ```no_run
    /// use kvim_terminal::EventSource;
    ///
    /// # async fn read() {
    /// let mut source = EventSource::from_terminal();
    /// while let Some(event) = source.next_event().await {
    ///     let _ = event;
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn from_terminal() -> Self {
        Self {
            events: EventStream::new(),
            pending: None,
        }
    }
}

impl<S> EventSource<S>
where
    S: Stream<Item = io::Result<CrosstermEvent>> + Unpin,
{
    /// Reads events from the supplied crossterm event stream.
    pub const fn new(events: S) -> Self {
        Self {
            events,
            pending: None,
        }
    }

    async fn next_raw(&mut self) -> Option<io::Result<CrosstermEvent>> {
        match self.pending.take() {
            Some(event) => Some(event),
            None => self.events.next().await,
        }
    }

    async fn coalesce_pointer(&mut self, mut pointer: PointerEvent) -> PointerEvent {
        // The count of merged events has the type of the wheel tick count, a
        // `u8`. That type is the only bound: one returned event holds at most
        // 255 raw events, so a stream that is always ready still returns.
        let mut events_coalesced = 1_u8;
        while events_coalesced < u8::MAX
            && match pointer.action() {
                // A motion and a drag keep one position, so the loop counter is
                // their only bound. Wheel ticks accumulate, so they stop at the
                // end of the tick type.
                PointerAction::Motion | PointerAction::Drag(_) => true,
                PointerAction::Wheel(wheel) => wheel.ticks() < u8::MAX,
                PointerAction::Press(_) | PointerAction::Release(_) => false,
            }
        {
            // Poll with this task's waker. EventStream keeps one wake task active,
            // so a no-op waker here can prevent the following read from waking.
            let Some(next) = poll_fn(|context| {
                Poll::Ready(match Pin::new(&mut self.events).poll_next(context) {
                    Poll::Ready(next) => Some(next),
                    Poll::Pending => None,
                })
            })
            .await
            else {
                break;
            };
            let Some(next) = next else {
                break;
            };
            let Ok(raw) = next else {
                self.pending = Some(next);
                break;
            };
            match TerminalEvent::from_crossterm(raw.clone()) {
                Ok(TerminalEvent::Pointer(next_pointer))
                    if can_merge_pointer(pointer, next_pointer) =>
                {
                    merge_pointer(&mut pointer, next_pointer);
                    events_coalesced += 1;
                }
                _ => {
                    self.pending = Some(Ok(raw));
                    break;
                }
            }
        }
        pointer
    }

    /// Returns an event that waits now, without a wait.
    ///
    /// `None` means that no event waits or that the stream ended. The call
    /// passes every waiting event without a normalized form, so a key that
    /// waits behind a key release is still found.
    pub async fn ready_event(&mut self) -> Option<Result<TerminalEvent, TerminalError>> {
        loop {
            // Poll with this task's waker. EventStream keeps one wake task
            // active, so a no-op waker here can prevent the next read from
            // waking.
            let read = {
                let mut next = pin!(self.next_read());
                poll_fn(|context| {
                    Poll::Ready(match next.as_mut().poll(context) {
                        Poll::Ready(read) => read,
                        Poll::Pending => None,
                    })
                })
                .await
            };
            match read? {
                Read::Event(event) => return Some(event),
                Read::Skipped => {}
            }
        }
    }

    /// Returns the next normalized terminal event.
    ///
    /// The function returns `None` after the stream ends. A rejection that
    /// still names input becomes [`TerminalEvent::Unsupported`], so a key with
    /// an unsupported modifier never degrades into the binding of the
    /// unmodified key, and an over-long paste block never inserts a part of
    /// itself. A Shift-modified pointer event is skipped so the terminal owns
    /// native selection. An empty paste block or key release names no input
    /// and is skipped.
    ///
    /// The function coalesces immediately-ready compatible motions, drags, or
    /// wheel events. A press and a release bound a gesture, so neither merges
    /// and neither merges across. It retains the first incompatible event for
    /// the next call.
    ///
    /// `Alt` over a key that no chord folds is `Esc` and then the key: the
    /// call returns `Esc` and retains the key for the next call.
    ///
    /// A skipped event is no failure, and the function skips any number of
    /// them. It yields to its caller once after each one, so a terminal that
    /// sends such events without a pause cannot keep the other arms of a
    /// `select` from running. A skipped event holds no input, so the
    /// operation stays cancel safe at that yield.
    pub async fn next_event(&mut self) -> Option<Result<TerminalEvent, TerminalError>> {
        loop {
            match self.next_read().await? {
                Read::Event(event) => return Some(event),
                Read::Skipped => yield_once().await,
            }
        }
    }

    /// Reads one raw event and normalizes it.
    async fn next_read(&mut self) -> Option<Read> {
        let event = match self.next_raw().await? {
            Ok(event) => event,
            Err(error) => return Some(Read::Event(Err(TerminalError::Read(error)))),
        };
        if let CrosstermEvent::Key(key) = event
            && let Some(following) = escape_prefixed(key)
        {
            // `pending` is empty here: `next_raw` took its event.
            self.pending = Some(Ok(CrosstermEvent::Key(following)));
            return Some(Read::Event(Ok(TerminalEvent::Key(Key::plain(
                KeyCode::Esc,
            )))));
        }
        Some(match TerminalEvent::from_crossterm(event) {
            Ok(TerminalEvent::Pointer(pointer)) => Read::Event(Ok(TerminalEvent::Pointer(
                self.coalesce_pointer(pointer).await,
            ))),
            Ok(normalized) => Read::Event(Ok(normalized)),
            // A key release is the other half of a press that already
            // reported its input. `REPORT_EVENT_TYPES` makes a terminal
            // send one after every key, so reporting it as unsupported
            // would clear the pending sequence between the two presses of
            // every multi-key binding.
            Err(
                EventRejection::Key(KeyRejection::Release)
                | EventRejection::Focus
                | EventRejection::MouseShift
                | EventRejection::Paste(PasteError::Empty),
            ) => Read::Skipped,
            Err(EventRejection::Key(_) | EventRejection::Paste(PasteError::TooLong { .. })) => {
                Read::Event(Ok(TerminalEvent::Unsupported))
            }
        })
    }
}

/// What one raw terminal event became.
enum Read {
    /// A normalized event, or a failure of the read.
    Event(Result<TerminalEvent, TerminalError>),
    /// An event that names no input.
    Skipped,
}

/// Returns control to the caller of the task once, and asks for the next poll
/// at once.
async fn yield_once() {
    let mut yielded = false;
    poll_fn(|context| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        context.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
