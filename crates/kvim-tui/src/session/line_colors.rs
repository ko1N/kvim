//! The line-engine colors of the session: the engine rule of each buffer, the
//! job for the lines that the windows show, and its result.
//!
//! A large file, a whole file above the threshold, and a whole file whose
//! first analysis is late after the wait notice delay take the colors of the
//! line engine. The Tree-sitter colors replace them when the analysis arrives
//! (`docs/large-files.md`, D-046).
//!
//! One job runs at a time. The job that waits is the view itself: the next
//! transition after a result builds the job for the newest view and revision,
//! so a newer view or revision replaces the waiting job. A job reads at most
//! one page in front of its view and three screens, so it needs no deadline.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use kvim_core::{BufferRevision, TextBuffer};
use kvim_language::{
    BufferSyntax, ColorEngine, ColorFacts, HighlightFailure, HighlightSpan, LineColorRequest,
    LineColors, LineStates, line_syntax,
};
use kvim_workspace::BufferId;

use super::analysis::{AnalysisCx, AnalysisState};
use super::large_file::LargeAccess;
use super::types::Redraw;
use super::waiting::WAIT_NOTICE_DELAY;

/// The line-engine state of one buffer.
#[derive(Debug, Default)]
pub(super) struct BufferLines {
    /// The newest accepted colors, without their states.
    colors: Option<LineColors>,
    /// The edit revision of the accepted colors.
    colors_revision: Option<BufferRevision>,
    /// The kept states, one before each page start that a job passed.
    states: LineStates,
    /// The edit revision that the kept states describe.
    states_revision: Option<BufferRevision>,
    /// The elapsed time at which the first analysis was asked for.
    pub(super) first_asked: Option<Duration>,
}

impl BufferLines {
    /// Returns the spans of the newest accepted colors.
    pub(super) fn spans(&self) -> &[HighlightSpan] {
        self.colors.as_ref().map_or(&[][..], LineColors::spans)
    }

    /// Returns the number of kept states.
    #[cfg(test)]
    pub(super) fn kept_states(&self) -> usize {
        self.states.len()
    }

    /// Moves the kept states over one change whose first changed line is
    /// `first`, or drops them for a change without lines.
    pub(super) fn edited(
        &mut self,
        before: BufferRevision,
        after: BufferRevision,
        first: Option<usize>,
    ) {
        match (first, self.states_revision == Some(before)) {
            (Some(first), true) => self.states.edited(first),
            _ => self.states.clear(),
        }
        self.states_revision = Some(after);
    }
}

/// One job of the line engine for a worker.
#[derive(Debug)]
pub(crate) struct LineColorJob {
    buffer: BufferId,
    revision: BufferRevision,
    text: TextBuffer,
    /// The file of a large buffer, whose pages the worker reads.
    access: Option<LargeAccess>,
    request: LineColorRequest,
}

/// The result of one [`LineColorJob`].
#[derive(Debug)]
pub(crate) struct LineColorResult {
    buffer: BufferId,
    revision: BufferRevision,
    outcome: Result<LineColors, HighlightFailure>,
}

impl LineColorJob {
    /// Colors the lines of the job. The call blocks and may read the file,
    /// so only a worker calls it. It asks the cancel signal at each line.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> LineColorResult {
        let Self {
            buffer,
            revision,
            mut text,
            access,
            request,
        } = self;
        let signal = || cancellation.is_cancelled();
        let outcome = match access {
            Some(access) => {
                let (outcome, _pages) = access.on_worker(
                    &mut text,
                    cancellation,
                    |text| request.run(text, &signal),
                    |_, _| Vec::new(),
                );
                outcome
            }
            None => request.run(&text, &signal),
        };
        LineColorResult {
            buffer,
            revision,
            outcome,
        }
    }
}

impl AnalysisState {
    /// Returns the facts of the engine rule for the active buffer, with the
    /// line syntax of its language.
    fn color_facts(
        &self,
        cx: &AnalysisCx<'_>,
        buffer: BufferId,
    ) -> Option<(ColorFacts, Option<&'static str>)> {
        let file = cx.buffers.get(buffer)?;
        let adapter = self.languages.adapter(file.path()?).ok()?;
        let syntax = line_syntax(adapter);
        let text = file.text();
        let entry = self.buffers.get(&buffer);
        let first_asked = entry.and_then(|entry| entry.lines.first_asked);
        let facts = ColorFacts {
            large: text.is_large(),
            bytes: u64::try_from(text.len_bytes()).unwrap_or(u64::MAX),
            threshold: cx.files.large_file_bytes,
            analysis: entry.is_some_and(|entry| entry.syntax.analysis().is_some()),
            late: first_asked
                .is_some_and(|asked| cx.now.saturating_sub(asked) >= WAIT_NOTICE_DELAY),
            line_syntax: syntax.is_some(),
            large_file_colors: cx.files.large_file_colors,
        };
        Some((facts, syntax))
    }

    /// Reports whether one buffer gets a Tree-sitter analysis.
    pub(super) fn parses_tree(&self, cx: &AnalysisCx<'_>, buffer: BufferId) -> bool {
        self.color_facts(cx, buffer)
            .is_some_and(|(facts, _)| facts.parses_tree())
    }

    /// Returns the time at which the first analysis of the active buffer is
    /// late, while the line engine has not colored it yet.
    pub(super) fn late_deadline(&self, cx: &AnalysisCx<'_>) -> Option<Duration> {
        let (facts, _) = self.color_facts(cx, cx.active)?;
        let entry = self.buffers.get(&cx.active)?;
        if !facts.parses_tree() || facts.analysis || !facts.line_syntax || facts.late {
            return None;
        }
        entry
            .lines
            .first_asked
            .map(|asked| asked.saturating_add(WAIT_NOTICE_DELAY))
    }

    /// Returns the line-engine job that the active buffer needs, if any.
    ///
    /// `access` is the file of a large buffer. The unit never parses, so the
    /// event loop hands the job to the bounded worker service.
    pub(super) fn take_line_request(
        &mut self,
        cx: &AnalysisCx<'_>,
        access: Option<LargeAccess>,
    ) -> Option<LineColorJob> {
        if self.lines_running.is_some() || cx.shown.is_empty() {
            return None;
        }
        let (facts, syntax) = self.color_facts(cx, cx.active)?;
        let buffer = cx.active;
        let text = cx.buffers.get(buffer)?.text();
        let entry = self.buffers.entry(buffer).or_default();
        if !facts.parses_tree() && facts.analysis {
            // A whole file that grew above the threshold drops its tree.
            entry.syntax = BufferSyntax::default();
        }
        if facts.engine() != ColorEngine::Lines {
            return None;
        }
        let syntax = syntax?;
        let revision = text.edit_revision();
        let lines = &mut entry.lines;
        if lines.states_revision != Some(revision) {
            // A change that no edit reported relates no line to the old text.
            lines.states.clear();
            lines.states_revision = Some(revision);
        }
        let current = lines.colors_revision == Some(revision);
        if current
            && lines
                .colors
                .as_ref()
                .is_some_and(|colors| colors.covers(&cx.shown))
        {
            return None;
        }
        let request = LineColorRequest::new(syntax, &lines.states, cx.shown.iter().cloned());
        self.lines_running = Some(buffer);
        Some(LineColorJob {
            buffer,
            revision,
            text: text.snapshot(),
            access,
            request,
        })
    }

    /// Publishes one line-engine result while its buffer keeps the revision
    /// of the job.
    pub(super) fn apply_line_result(
        &mut self,
        result: LineColorResult,
        cx: &AnalysisCx<'_>,
    ) -> Redraw {
        self.lines_running = None;
        let Some(file) = cx.buffers.get(result.buffer) else {
            return Redraw::Skipped;
        };
        let Ok(mut colors) = result.outcome else {
            return Redraw::Skipped;
        };
        if file.text().edit_revision() != result.revision {
            return Redraw::Skipped;
        }
        let tree = self.parses_tree(cx, result.buffer);
        let Some(entry) = self.buffers.get_mut(&result.buffer) else {
            return Redraw::Skipped;
        };
        if entry.lines.states_revision == Some(result.revision) {
            entry.lines.states.merge(colors.take_states());
        }
        if tree && entry.syntax.analysis().is_some() {
            // The Tree-sitter colors arrived while the job ran.
            return Redraw::Skipped;
        }
        entry.lines.colors = Some(colors);
        entry.lines.colors_revision = Some(result.revision);
        Redraw::Needed
    }

    /// Reports that the line-engine job ended without a result.
    pub(super) fn abandon_line_request(&mut self) {
        self.lines_running = None;
    }
}

#[cfg(test)]
#[path = "line_colors_tests.rs"]
mod tests;
