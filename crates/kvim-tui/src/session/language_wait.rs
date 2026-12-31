//! The wait for a language server, which holds no key and has no deadline.
//!
//! A hover or definition question belongs to the place that asked. A cursor
//! move, an edit, a focus change, a newer question, a format, and `Ctrl-C`
//! withdraw it, and the servers receive `$/cancelRequest`. The findings of an
//! older text stay visible, and the statusline names them after the notice
//! delay. See `docs/language-services.md` and `docs/responsiveness.md`.
//!
//! [`LanguageWait`] owns what that wait shows: the notice of a running wait,
//! the state of findings that describe an older text, and the float of the
//! last answer. The coordinator passes the facts in as values.

use std::time::Duration;

use kvim_core::BufferRevision;
use kvim_workspace::BufferId;

use super::messages::{Message, MessageLevel};
use super::out::Sinks;
use super::types::Redraw;
use super::waiting::WAIT_NOTICE_DELAY;
use crate::float::{Float, FloatStep};

/// One question about the symbol under the cursor.
#[derive(Clone, Copy, Debug)]
pub(super) enum PositionQuestion {
    /// Move the cursor to the definition of the symbol.
    Definition,
    /// Show the hover text of the symbol.
    Hover,
}

/// One continuous wait of the user.
#[derive(Debug)]
pub(super) struct Wait {
    since: Duration,
    /// The notice that this wait showed last, or that an unread error held back.
    noticed: Option<String>,
}

/// The findings of an older text that the active buffer shows.
#[derive(Clone, Copy, Debug)]
pub(super) struct OlderFindings {
    buffer: BufferId,
    revision: BufferRevision,
    /// The elapsed time of the host at which the wait for the text started.
    since: Duration,
    /// Whether the statusline names the state. A shown state stays until the
    /// findings are current, so typing never makes it flicker.
    shown: bool,
}

impl OlderFindings {
    /// Reports whether the statusline names the state for one buffer.
    pub(super) fn names(self, buffer: BufferId) -> bool {
        self.shown && self.buffer == buffer
    }
}

/// What the wait for a language server shows.
#[derive(Default)]
pub(super) struct LanguageWait {
    /// The wait that the notice counts, while one runs.
    wait: Option<Wait>,
    /// The findings of an older text that the active buffer shows.
    older: Option<OlderFindings>,
    /// The open floating overlay of the language services.
    float: Option<Float>,
}

impl LanguageWait {
    /// Shows or removes the notice of a wait, after one transition.
    ///
    /// `text` is what the wait names now, or `None` while nothing waits. The
    /// session reads no clock, so the wait counts from the elapsed time that the
    /// sinks hold.
    pub(super) fn refresh_notice(&mut self, text: Option<String>, out: &mut Sinks) -> Redraw {
        let Some(text) = text else {
            self.wait = None;
            if out
                .messages
                .message
                .as_ref()
                .is_some_and(Message::is_wait_notice)
            {
                out.messages.message = None;
                out.redraw(Redraw::Needed);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        };
        let now = out.clock;
        let wait = self.wait.get_or_insert(Wait {
            since: now,
            noticed: None,
        });
        if now.saturating_sub(wait.since) < WAIT_NOTICE_DELAY
            || wait.noticed.as_ref() == Some(&text)
        {
            return Redraw::Skipped;
        }
        wait.noticed = Some(text.clone());
        // An error that the user has not answered with a key stays.
        if out
            .messages
            .message
            .as_ref()
            .is_some_and(Message::is_unread)
        {
            return Redraw::Skipped;
        }
        out.message(text, MessageLevel::Info);
        if let Some(message) = &mut out.messages.message {
            message.wait_notice = true;
        }
        out.redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Returns the time at which the notice of the running wait appears.
    pub(super) fn deadline(&self) -> Option<Duration> {
        self.wait
            .as_ref()
            .filter(|wait| wait.noticed.is_none())
            .map(|wait| wait.since.saturating_add(WAIT_NOTICE_DELAY))
    }

    /// Ends the wait, so the next wait counts its own time, and removes its
    /// notice from the message line. Reports whether a notice was removed.
    pub(super) fn end_wait(&mut self, out: &mut Sinks) -> bool {
        self.wait = None;
        let notice = out
            .messages
            .message
            .as_ref()
            .is_some_and(|message| message.wait_notice);
        if notice {
            out.messages.message = None;
        }
        notice
    }

    /// Starts, shows, or ends the state of findings that describe an older text.
    ///
    /// `behind` is the revision of the active buffer while its findings are
    /// owed, and `None` while they are current. The state appears after the
    /// notice delay without a newer text, so an answer that follows a key shows
    /// nothing.
    pub(super) fn refresh_older(
        &mut self,
        buffer: BufferId,
        behind: Option<BufferRevision>,
        out: &mut Sinks,
    ) -> Redraw {
        let was_shown = self.older.is_some_and(|older| older.shown);
        let Some(revision) = behind else {
            self.older = None;
            return if was_shown {
                Redraw::Needed
            } else {
                Redraw::Skipped
            };
        };
        let now = out.clock;
        let older = match self.older {
            Some(older)
                if older.buffer == buffer && (older.shown || older.revision == revision) =>
            {
                older
            }
            _ => OlderFindings {
                buffer,
                revision,
                since: now,
                shown: false,
            },
        };
        let shown = older.shown || now.saturating_sub(older.since) >= WAIT_NOTICE_DELAY;
        self.older = Some(OlderFindings { shown, ..older });
        if shown == was_shown {
            return Redraw::Skipped;
        }
        out.redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Returns the time at which the state of older findings appears.
    pub(super) fn older_deadline(&self) -> Option<Duration> {
        self.older
            .filter(|older| !older.shown)
            .map(|older| older.since.saturating_add(WAIT_NOTICE_DELAY))
    }

    /// Returns the findings of an older text that the active buffer shows.
    pub(super) const fn older_findings(&self) -> Option<OlderFindings> {
        self.older
    }

    /// Returns the open float, if one is open.
    pub(super) const fn float(&self) -> Option<&Float> {
        self.float.as_ref()
    }

    /// Opens one float, which replaces the open one.
    pub(super) fn show_float(&mut self, float: Float) {
        self.float = Some(float);
    }

    /// Scrolls the open float by one step and reports whether it moved.
    pub(super) fn scroll_float(&mut self, step: FloatStep) -> bool {
        self.float.as_mut().is_some_and(|float| float.scroll(step))
    }

    /// Closes the open float and reports whether one was open.
    pub(super) fn close_float(&mut self) -> Redraw {
        if self.float.take().is_some() {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }
}

#[cfg(test)]
#[path = "language_wait_tests.rs"]
mod tests;
