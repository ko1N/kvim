//! The syntax analysis of the session: the request for one buffer or one
//! preview, and the result that the session accepts or rejects.
//!
//! Parsing never runs on the event loop. A result for an obsolete buffer
//! version is rejected. See `docs/language-services.md`.

use std::collections::BTreeMap;
use std::mem;
use std::ops::Range;
use std::sync;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use kvim_core::{BufferRevision, EditTransaction, TextBuffer};
use kvim_language::{
    Analysis, AnalysisError, AnalysisInput, BufferSyntax, HighlightSpan, LanguageAdapter,
    LanguageRegistry, Publication, SyntaxHighlighter, SyntaxTree,
};
use kvim_settings::FileSettings;
use kvim_workspace::{BufferId, Buffers, PreviewKey};

use super::line_colors::BufferLines;
use super::messages::MessageLevel;
use super::out::Sinks;
use super::types::{JOB_ANALYSIS, JOB_OBSOLETE, Redraw};
use crate::picker::PickerState;

/// The syntax analysis of one session: its adapters, its highlighter, and the
/// state of every buffer that an adapter serves.
pub(super) struct AnalysisState {
    /// The language adapters of this build. Only an adapter selects a path.
    pub(super) languages: LanguageRegistry,
    /// The highlighter that every analysis job of this session shares.
    ///
    /// One analysis runs at a time, so one highlighter keeps the compiled query
    /// of each language that the session opened, and it releases every one of
    /// them with the session.
    pub(super) highlighter: Arc<Mutex<SyntaxHighlighter>>,
    /// The analysis state of every buffer that a language adapter serves.
    pub(super) buffers: BTreeMap<BufferId, BufferAnalysis>,
    /// The text that the analysis job which runs now describes.
    ///
    /// One job runs at a time, so a newer buffer version and a newer picker
    /// preview each replace the job that they supersede instead of adding a
    /// second one.
    pub(super) pending: Option<AnalysisTarget>,
    /// The buffer whose line-engine job runs now. One such job runs at a time.
    pub(super) lines_running: Option<BufferId>,
}

impl AnalysisState {
    /// Creates the state of a session that opened no buffer.
    pub(super) fn new() -> Self {
        Self {
            languages: LanguageRegistry::first_release(),
            highlighter: Arc::new(Mutex::new(SyntaxHighlighter::new())),
            buffers: BTreeMap::new(),
            pending: None,
            lines_running: None,
        }
    }
}

/// The text that one analysis job describes.
///
/// The two kinds share one worker slot, one highlighter, and one publication
/// path. Each one carries the identity that its own transition rejects an
/// obsolete answer by: the buffer revision of an open file, or the
/// [`PreviewKey`] of one picker row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum AnalysisTarget {
    /// One open buffer, at the revision that the job read.
    Buffer {
        /// The buffer that the job analyzes.
        buffer: BufferId,
        /// The revision whose text the job read.
        revision: BufferRevision,
    },
    /// The preview text of one picker row.
    Preview(PreviewKey),
}

impl AnalysisTarget {
    /// Reports whether the job analyzes the text of one named buffer.
    pub(super) fn analyzes(&self, buffer: BufferId) -> bool {
        match self {
            Self::Buffer { buffer: named, .. } => *named == buffer,
            Self::Preview(_) => false,
        }
    }
}

/// The text of one analysis job.
///
/// A buffer job carries a snapshot of the buffer, which shares the text and
/// copies nothing. The worker builds the one string that the parser reads, so
/// an edit never copies the complete text on the terminal event loop.
pub(super) enum AnalysisSource {
    /// The snapshot of one buffer revision.
    Buffer(TextBuffer),
    /// The bounded text of one picker preview.
    Preview(String),
    /// The accepted analysis of the current revision, whose kept tree a
    /// scroll walks over other lines without a parse.
    Walk(Analysis),
}

/// One analysis job that the bounded worker service runs.
///
/// The session builds the job and never runs it, so parsing stays off the
/// terminal event loop. See `docs/language-services.md`.
pub struct AnalysisRequest {
    target: AnalysisTarget,
    adapter: &'static dyn LanguageAdapter,
    source: AnalysisSource,
    /// The revision that the source holds.
    revision: BufferRevision,
    /// The moved tree of the previous buffer version, if the session holds it.
    reuse: Option<SyntaxTree>,
    /// The lines that the highlight walk visits, or `None` for all of them.
    lines: Option<Vec<Range<usize>>>,
    /// The highlighter that the session owns.
    ///
    /// One analysis runs at a time, so the jobs share one highlighter and every
    /// later analysis of a language reuses its compiled query. The lock is free
    /// whenever a job starts, because the publication gate admits one analysis.
    highlighter: Arc<Mutex<SyntaxHighlighter>>,
}

impl AnalysisRequest {
    /// Returns the buffer that the job analyzes, or `None` for a picker
    /// preview.
    #[must_use]
    pub const fn buffer(&self) -> Option<BufferId> {
        match self.target {
            AnalysisTarget::Buffer { buffer, .. } => Some(buffer),
            AnalysisTarget::Preview(_) => None,
        }
    }

    /// Parses the source and collects the highlight spans.
    ///
    /// The call runs on the worker service. It checks the cancellation token,
    /// so a superseded job stops as early as the parser allows.
    #[must_use]
    pub fn run(self, cancellation: &CancellationToken) -> AnalysisResult {
        let mut highlighter = self
            .highlighter
            .lock()
            .unwrap_or_else(sync::PoisonError::into_inner);
        let source: Arc<str> = match self.source {
            AnalysisSource::Buffer(text) => Arc::from(text.to_string()),
            AnalysisSource::Preview(text) => Arc::from(text),
            AnalysisSource::Walk(accepted) => {
                let lines = self.lines.unwrap_or_default();
                return AnalysisResult {
                    target: self.target,
                    outcome: accepted.showing(lines, &mut highlighter, cancellation),
                };
            }
        };
        let mut input = AnalysisInput::new(self.revision, source);
        if let Some(tree) = self.reuse {
            input = input.reusing(tree);
        }
        if let Some(lines) = self.lines {
            input = input.showing(lines);
        }
        AnalysisResult {
            target: self.target,
            outcome: self.adapter.analyze(&input, &mut highlighter, cancellation),
        }
    }
}

/// The result of one analysis job.
///
/// Highlighting is decoration, so a typed failure renders plain text and
/// changes no buffer content.
pub struct AnalysisResult {
    pub(super) target: AnalysisTarget,
    pub(super) outcome: Result<Analysis, AnalysisError>,
}

/// The analysis state of one buffer.
///
/// The holder keeps the newest accepted result and the tree that the next parse
/// reuses. The reuse entry carries the buffer version that its tree describes,
/// so a version that the session did not move the tree over cannot serve a
/// later parse.
#[derive(Debug, Default)]
pub(super) struct BufferAnalysis {
    pub(super) syntax: BufferSyntax,
    reuse: Option<(BufferRevision, SyntaxTree)>,
    /// The revision whose analysis failed.
    ///
    /// The same text fails the same way, so the session asks for no further
    /// job until the revision changes. The buffer renders plain text.
    failed: Option<BufferRevision>,
    /// The colors of the line engine, which the buffer shows until a
    /// Tree-sitter analysis exists (`docs/large-files.md`).
    pub(super) lines: BufferLines,
}

impl BufferAnalysis {
    /// Returns the highlight spans of the newest accepted result.
    ///
    /// A Tree-sitter analysis replaces the colors of the line engine.
    pub(super) fn highlights(&self) -> &[HighlightSpan] {
        if self.syntax.analysis().is_some() {
            self.syntax.highlights()
        } else {
            self.lines.spans()
        }
    }
}

/// Returns the lines that one buffer analysis walks for the shown lines.
///
/// The walk adds one screen above and one below each window, so a scroll of
/// less than a screen keeps its colors while the next walk runs. A buffer that
/// no window shows walks the complete tree.
fn walked_lines(shown: &[Range<usize>]) -> Option<Vec<Range<usize>>> {
    if shown.is_empty() {
        return None;
    }
    Some(
        shown
            .iter()
            .map(|range| {
                let height = range.end - range.start;
                range.start.saturating_sub(height)..range.end.saturating_add(height)
            })
            .collect(),
    )
}

/// What one analysis call reads and may update outside the analysis state.
pub(super) struct AnalysisCx<'a> {
    /// The loaded buffers, which supply the text of a buffer job.
    pub(super) buffers: &'a Buffers,
    /// The buffer that the focused window shows.
    pub(super) active: BufferId,
    /// The lines of that buffer that its windows show.
    pub(super) shown: Vec<Range<usize>>,
    /// The open picker, which supplies and receives the preview highlight.
    pub(super) picker: Option<&'a mut PickerState>,
    /// The elapsed time of the host, for the late first analysis.
    pub(super) now: Duration,
    /// The file settings: the threshold and the large-file colors.
    pub(super) files: FileSettings,
}

impl AnalysisState {
    /// Moves the reuse tree of one buffer over one applied transaction.
    ///
    /// The move costs one step for each change, so the next analysis reparses
    /// incrementally. A version that the session cannot move the tree over, such
    /// as an undo or a redo, drops the tree, and the next analysis parses the
    /// complete source instead of reusing a tree that describes other text.
    pub(super) fn advance_syntax(
        &mut self,
        buffer: BufferId,
        before: &TextBuffer,
        after: BufferRevision,
        applied: Option<&EditTransaction>,
    ) {
        let Some(entry) = self.buffers.get_mut(&buffer) else {
            return;
        };
        let Some((version, tree)) = entry.reuse.take() else {
            return;
        };
        if version != before.revision() {
            return;
        }
        // One command commits at most one transaction. A longer list would need
        // the buffer between the transactions, which no caller holds.
        let Some(transaction) = applied else {
            if after == before.revision() {
                entry.reuse = Some((version, tree));
            }
            return;
        };
        // A tree that cannot move over the change is dropped, and the next
        // parse reads the complete text.
        entry.reuse = tree
            .edited(before, transaction)
            .ok()
            .map(|tree| (after, tree));
    }

    /// Returns the analysis job that the visible text needs, if any.
    ///
    /// The unit never parses, so the event loop hands the job to the bounded
    /// worker service. Each job carries the identity of its source, and
    /// [`AnalysisState::apply_result`] rejects an obsolete result. A text that
    /// no language adapter serves needs no job and renders plain text. See
    /// `docs/language-services.md`.
    ///
    /// An open picker covers the complete terminal, so its preview comes before
    /// the buffer below it. Both share one worker slot, so this transition
    /// starts no second job while the job that it already asked for still runs.
    pub(super) fn take_request(&mut self, cx: &mut AnalysisCx<'_>) -> Option<AnalysisRequest> {
        self.take_preview_request(cx)
            .or_else(|| self.take_buffer_request(cx))
    }

    /// Returns the analysis job of the picker preview, if it needs one.
    ///
    /// The preview text is loose text, not a buffer, so the job carries the
    /// [`PreviewKey`] of the selected row as its identity. A preview of a file
    /// that no adapter serves answers no span at all, which paints plain text
    /// and asks for no further job.
    fn take_preview_request(&mut self, cx: &mut AnalysisCx<'_>) -> Option<AnalysisRequest> {
        let key = cx.picker.as_deref()?.highlight_wanted()?.clone();
        let Ok(adapter) = self.languages.adapter(key.path()) else {
            // The empty answer paints exactly what the preview already paints,
            // so the frame needs no redraw.
            let _ = cx.picker.as_deref_mut()?.apply_highlight(&key, Vec::new());
            return None;
        };
        let target = AnalysisTarget::Preview(key);
        if self.pending.as_ref() == Some(&target) {
            return None;
        }
        let source = cx.picker.as_deref()?.preview_source()?;
        self.pending = Some(target.clone());
        Some(AnalysisRequest {
            target,
            adapter,
            // The preview is one region of one file and never an edit history,
            // so it reuses no tree and carries the first revision.
            source: AnalysisSource::Preview(source),
            revision: BufferRevision::default(),
            reuse: None,
            lines: None,
            highlighter: Arc::clone(&self.highlighter),
        })
    }

    /// Returns the analysis job that the active buffer needs, if any.
    ///
    /// A buffer without a path, or without an adapter, needs no job and renders
    /// plain text.
    ///
    /// A running preview highlight holds the shared slot until it answers. The
    /// two kinds submit through one slot, and a submission cancels the job that
    /// held it, so a buffer job started here would cancel the preview job that
    /// [`AnalysisState::take_preview_request`] is still waiting for. That
    /// preview would then ask again, cancel this job in turn, and neither kind
    /// would ever finish. The preview covers the buffer while it runs, so it
    /// keeps the slot and the buffer job follows it.
    fn take_buffer_request(&mut self, cx: &AnalysisCx<'_>) -> Option<AnalysisRequest> {
        if matches!(self.pending, Some(AnalysisTarget::Preview(_))) {
            return None;
        }
        let buffer = cx.active;
        // A large file has no syntax tree, and a whole file above the
        // threshold loses it (`docs/large-files.md`).
        if !self.parses_tree(cx, buffer) {
            return None;
        }
        let file = cx.buffers.get(buffer)?;
        let adapter = self.languages.adapter(file.path()?).ok()?;
        let revision = file.text().revision();
        let target = AnalysisTarget::Buffer { buffer, revision };
        if self.pending.as_ref() == Some(&target) {
            return None;
        }
        let entry = self.buffers.entry(buffer).or_default();
        if entry.failed == Some(revision) {
            return None;
        }
        let lines = walked_lines(&cx.shown);
        if let Some(accepted) = entry
            .syntax
            .analysis()
            .filter(|analysis| analysis.revision() == revision)
        {
            // The text is current. A scroll past the walked lines walks the
            // kept tree again and parses nothing.
            if accepted.covers(&cx.shown) {
                return None;
            }
            self.pending = Some(target.clone());
            return Some(AnalysisRequest {
                target,
                adapter,
                source: AnalysisSource::Walk(accepted.clone()),
                revision,
                reuse: None,
                lines,
                highlighter: Arc::clone(&self.highlighter),
            });
        }
        if entry.syntax.analysis().is_none() && entry.lines.first_asked.is_none() {
            // The line engine colors the view when this first analysis is late.
            entry.lines.first_asked = Some(cx.now);
        }
        let reuse = entry
            .reuse
            .as_ref()
            .filter(|(reuse_version, _)| *reuse_version == revision)
            .map(|(_, tree)| tree.clone());
        self.pending = Some(target.clone());
        Some(AnalysisRequest {
            target,
            adapter,
            // The snapshot shares the text. The worker copies it.
            source: AnalysisSource::Buffer(file.text().snapshot()),
            revision,
            reuse,
            lines,
            highlighter: Arc::clone(&self.highlighter),
        })
    }

    /// Publishes one completed analysis behind the identity gate of its source.
    ///
    /// A result for an obsolete buffer version, and a result for a picker row
    /// that the reader already left, both change nothing and enter no cache. A
    /// typed failure renders plain text and keeps the buffer editable.
    ///
    /// Neither outcome reaches the message line, because highlighting is
    /// decoration. Both therefore reach the editor log, so a user reads why one
    /// file lost its highlighting. See `docs/responsiveness.md`.
    #[must_use]
    pub(super) fn apply_result(
        &mut self,
        result: AnalysisResult,
        cx: &mut AnalysisCx<'_>,
        out: &mut Sinks,
    ) -> Redraw {
        self.pending = None;
        match result.target {
            AnalysisTarget::Buffer { buffer, revision } => {
                self.publish_buffer(buffer, revision, result.outcome, cx.buffers, out)
            }
            AnalysisTarget::Preview(key) => {
                Self::publish_preview(&key, result.outcome, cx.picker.as_deref_mut(), out)
            }
        }
    }

    /// Publishes one completed buffer analysis behind the buffer-version gate.
    fn publish_buffer(
        &mut self,
        buffer: BufferId,
        revision: BufferRevision,
        outcome: Result<Analysis, AnalysisError>,
        buffers: &Buffers,
        out: &mut Sinks,
    ) -> Redraw {
        let Some(file) = buffers.get(buffer) else {
            // The buffer left the list while the job ran.
            return Redraw::Skipped;
        };
        let current = file.text().revision();
        let analysis = match outcome {
            Ok(analysis) => analysis,
            // A cancelled job says nothing about its text, so the next
            // transition asks again.
            Err(AnalysisError::Cancelled) => {
                out.job(JOB_ANALYSIS, MessageLevel::Info, "was cancelled");
                return Redraw::Skipped;
            }
            Err(error) => {
                out.job(
                    JOB_ANALYSIS,
                    MessageLevel::Warning,
                    &format!("failed: {error}"),
                );
                return self.fail_buffer(buffer, revision, buffers);
            }
        };
        let Some(entry) = self.buffers.get_mut(&buffer) else {
            debug_assert!(
                false,
                "the session creates the entry when it builds the job"
            );
            return Redraw::Skipped;
        };
        if entry.syntax.accept(current, analysis) == Publication::Rejected {
            out.job(JOB_ANALYSIS, MessageLevel::Info, JOB_OBSOLETE);
            return Redraw::Skipped;
        }
        entry.reuse = entry
            .syntax
            .analysis()
            .map(|accepted| (current, accepted.tree().clone()));
        // The Tree-sitter colors replace the colors of the line engine.
        entry.lines = BufferLines::default();
        Redraw::Needed
    }

    /// Publishes the spans of one preview highlight behind its key gate.
    ///
    /// A failed analysis answers no span, so the preview paints plain text and
    /// asks for no further job. The log names the outcome instead, because a
    /// preview highlight is decoration.
    fn publish_preview(
        key: &PreviewKey,
        outcome: Result<Analysis, AnalysisError>,
        picker: Option<&mut PickerState>,
        out: &mut Sinks,
    ) -> Redraw {
        let spans = match outcome {
            Ok(analysis) => analysis.highlights().to_vec(),
            Err(error) => {
                out.job(
                    JOB_ANALYSIS,
                    MessageLevel::Warning,
                    &format!("failed: {error}"),
                );
                Vec::new()
            }
        };
        let Some(picker) = picker else {
            // The reader closed the overlay that asked for the highlight.
            return Redraw::Skipped;
        };
        picker.apply_highlight(key, spans)
    }

    /// Records that the analysis of one buffer revision failed.
    ///
    /// The same text fails the same way, so the unit asks for no further job of
    /// this revision. The spans of an older version would mark wrong text for as
    /// long as the revision stays, so the buffer renders plain text. A failure of
    /// a revision that the buffer already left changes nothing, and the next
    /// transition asks for the current one.
    fn fail_buffer(
        &mut self,
        buffer: BufferId,
        revision: BufferRevision,
        buffers: &Buffers,
    ) -> Redraw {
        let current = buffers.get(buffer).map(|file| file.text().revision());
        if current != Some(revision) {
            return Redraw::Skipped;
        }
        let entry = self.buffers.entry(buffer).or_default();
        let painted = !entry.highlights().is_empty();
        *entry = BufferAnalysis {
            failed: Some(revision),
            lines: mem::take(&mut entry.lines),
            ..BufferAnalysis::default()
        };
        if painted {
            Redraw::Needed
        } else {
            Redraw::Skipped
        }
    }

    /// Reports that one analysis job was cancelled, or never started.
    ///
    /// The buffer keeps its previous spans, and the next transition asks for the
    /// job again.
    pub(super) fn abandon(&mut self) {
        self.pending = None;
    }

    /// Reports that one analysis job ended without a result, for example at
    /// its deadline.
    ///
    /// A second job of the same text would end the same way, so the unit asks
    /// for none until the text changes.
    pub(super) fn fail(&mut self, cx: &mut AnalysisCx<'_>) -> Redraw {
        match self.pending.take() {
            Some(AnalysisTarget::Buffer { buffer, revision }) => {
                self.fail_buffer(buffer, revision, cx.buffers)
            }
            Some(AnalysisTarget::Preview(key)) => {
                // The empty answer paints plain text and ends the request.
                cx.picker.as_deref_mut().map_or(Redraw::Skipped, |picker| {
                    picker.apply_highlight(&key, Vec::new())
                })
            }
            None => Redraw::Skipped,
        }
    }
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
