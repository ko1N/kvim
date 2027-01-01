//! The floating overlay of the language services: its content and its scroll.
//!
//! A float keeps the complete answer. The overlay wraps it at the width of its
//! window and paints the rows that fit beside the cursor. A scroll action of
//! the float-scroll scope moves those rows, and every other key closes the
//! float. See `docs/language-services.md` and `docs/input-actions.md`.

use std::cell::Cell;

use kvim_input::Command;
use kvim_language::{Diagnostic, DiagnosticSeverity, MarkupDocument, MarkupKind, MarkupText};

use super::language::DiagnosticSource;

/// One row of a floating overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FloatRow {
    /// The text of the row, which the overlay wraps at its own width.
    pub(super) text: String,
    /// The severity that colors the row, or `None` for neutral text.
    pub(super) severity: Option<DiagnosticSeverity>,
}

/// What one floating overlay shows.
///
/// A markup document holds roles and structure, and a plain text holds neither.
/// The two therefore stay apart until the overlay paints them, because a
/// markdown parse of a plain text would remove the characters that mark up a
/// document. See `docs/language-services.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FloatContent {
    /// Rows of plain text, which the overlay wraps at its own width.
    Text(Vec<FloatRow>),
    /// One markup document, which the overlay renders at its own width.
    Markup(MarkupDocument),
}

/// One floating overlay of the language services.
///
/// The float is decoration. It changes no buffer text, no line mapping, and no
/// cursor position. It keeps the complete answer, a scroll action moves its
/// rows, and every other key closes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Float {
    /// The title band of the overlay.
    pub(super) title: &'static str,
    /// The complete content of the overlay. The overlay wraps it at its width
    /// and shows the rows that fit beside the cursor.
    pub(super) content: FloatContent,
    /// The scroll position, which the last paint clamped to the rows.
    ///
    /// The paint alone knows the width and the height of the float, so it
    /// writes back the clamped position. A scroll then starts from the rows
    /// that the reader saw.
    pub(super) scroll: Cell<FloatScroll>,
}

/// The scroll position of one float, as the last paint left it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FloatScroll {
    /// The first content row that the float shows.
    pub(super) top: usize,
    /// The content rows that the last paint showed.
    pub(super) shown: usize,
    /// Whether the content holds more rows than the last paint showed.
    pub(super) scrollable: bool,
}

/// One scroll step of the open float.
///
/// A float that holds more rows than it shows keeps the actions of the
/// float-scroll scope, so its content stays reachable. The shared registry
/// binds them to the keys that move a window in Neovim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FloatStep {
    /// [`Command::FloatScrollLineDown`]: one row down.
    LineDown,
    /// [`Command::FloatScrollLineUp`]: one row up.
    LineUp,
    /// [`Command::FloatScrollHalfDown`]: half of the shown rows down.
    HalfDown,
    /// [`Command::FloatScrollHalfUp`]: half of the shown rows up.
    HalfUp,
    /// [`Command::FloatScrollPageDown`]: the shown rows down.
    PageDown,
    /// [`Command::FloatScrollPageUp`]: the shown rows up.
    PageUp,
}

impl FloatStep {
    /// Returns the step that one action names, or `None` for every other
    /// action.
    #[must_use]
    pub(super) const fn of_command(command: Command) -> Option<Self> {
        match command {
            Command::FloatScrollLineDown => Some(Self::LineDown),
            Command::FloatScrollLineUp => Some(Self::LineUp),
            Command::FloatScrollHalfDown => Some(Self::HalfDown),
            Command::FloatScrollHalfUp => Some(Self::HalfUp),
            Command::FloatScrollPageDown => Some(Self::PageDown),
            Command::FloatScrollPageUp => Some(Self::PageUp),
            _ => None,
        }
    }
}

impl Float {
    /// Creates a float of one content, scrolled to its first row.
    fn new(title: &'static str, content: FloatContent) -> Self {
        Self {
            title,
            content,
            scroll: Cell::default(),
        }
    }

    /// Creates a float from one plain text.
    #[must_use]
    pub(super) fn text(title: &'static str, text: &str) -> Self {
        let rows = text
            .lines()
            .map(|line| FloatRow {
                text: line.to_owned(),
                severity: None,
            })
            .collect();
        Self::new(title, FloatContent::Text(rows))
    }

    /// Moves the rows of the float by one step and reports whether it moved.
    ///
    /// A float that shows every row keeps no step, so the caller closes it and
    /// resolves the key as usual. The paint clamps a step past the last row.
    pub(super) fn scroll(&mut self, step: FloatStep) -> bool {
        let scroll = self.scroll.get_mut();
        if !scroll.scrollable {
            return false;
        }
        let page = scroll.shown.max(1);
        let half = (page / 2).max(1);
        scroll.top = match step {
            FloatStep::LineDown => scroll.top.saturating_add(1),
            FloatStep::LineUp => scroll.top.saturating_sub(1),
            FloatStep::HalfDown => scroll.top.saturating_add(half),
            FloatStep::HalfUp => scroll.top.saturating_sub(half),
            FloatStep::PageDown => scroll.top.saturating_add(page),
            FloatStep::PageUp => scroll.top.saturating_sub(page),
        };
        true
    }

    /// Creates a float from the hover answers of every server.
    ///
    /// The answers join in declaration order, and one blank row separates two
    /// of them. Each answer of markdown carries its own document, because the
    /// code of a fence takes the highlight of its language where the answer
    /// arrives, so the float joins documents and never a markdown text.
    ///
    /// One answer of plain text makes the whole float plain text, because a
    /// markdown parse of a plain text loses the characters that mark up a
    /// document. The float then joins the texts of every answer.
    ///
    /// The float parses nothing. `kvim-language` names every block, every role,
    /// and every highlight span before the answer reaches this layer, so the
    /// terminal event loop paints a finished value.
    #[must_use]
    pub(super) fn hover(title: &'static str, answers: &[&MarkupText]) -> Self {
        if answers
            .iter()
            .all(|answer| answer.kind == MarkupKind::Markdown)
        {
            let document = answers
                .iter()
                .fold(MarkupDocument::default(), |joined, answer| {
                    joined.joined(&answer.document)
                });
            return Self::new(title, FloatContent::Markup(document));
        }

        let joined = answers
            .iter()
            .map(|answer| answer.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        Self::text(title, &joined)
    }

    /// Reports whether the float holds no content at all.
    #[must_use]
    pub(super) fn is_empty(&self) -> bool {
        match &self.content {
            FloatContent::Text(rows) => rows.is_empty(),
            FloatContent::Markup(document) => document.is_empty(),
        }
    }

    /// Creates a float from the diagnostics at one position.
    ///
    /// One position can carry several diagnostics, and the float shows every
    /// one of them. A blank row separates two diagnostics, so a reader sees
    /// where one message ends and the next one starts.
    ///
    /// `source` decides whether each message names the server that reported it.
    /// The caller reads that state from the buffer, so one diagnostic never
    /// gains or loses its name while the cursor moves.
    #[must_use]
    pub(super) fn diagnostics(
        title: &'static str,
        diagnostics: &[&Diagnostic],
        source: DiagnosticSource,
    ) -> Self {
        let rows = diagnostics
            .iter()
            .enumerate()
            .flat_map(|(position, diagnostic)| {
                let severity = diagnostic.severity;
                let name = match source {
                    DiagnosticSource::Shown => diagnostic.source.as_str(),
                    DiagnosticSource::Hidden => "",
                };
                let prefix = if name.is_empty() {
                    String::new()
                } else {
                    format!("{name}: ")
                };
                let separator = (position > 0).then(|| FloatRow {
                    text: String::new(),
                    severity: None,
                });
                separator.into_iter().chain(
                    diagnostic
                        .message
                        .lines()
                        .enumerate()
                        .map(move |(index, line)| FloatRow {
                            text: if index == 0 {
                                format!("{prefix}{line}")
                            } else {
                                line.to_owned()
                            },
                            severity: Some(severity),
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        Self::new(title, FloatContent::Text(rows))
    }
}
