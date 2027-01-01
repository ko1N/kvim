//! The engine rule of the syntax colors, and the line-engine jobs for the
//! visible lines (`docs/large-files.md`, D-046).
//!
//! A whole file takes the Tree-sitter colors. A large file, a whole file that
//! grew above the threshold, and a whole file whose first analysis is late
//! take the colors of the `syntect` line engine for the lines that the windows
//! show. The Tree-sitter colors replace them when the analysis arrives.
//!
//! A line-engine job parses from the nearest kept state to the end of the
//! view. It keeps a state at each page start that it passes. A view without a
//! near state starts one screen above the view with a fresh state, so the
//! colors there can be wrong until a construct ends.
//!
//! The job reads lines through the fallible buffer interface, so the owner runs
//! it on a worker over a snapshot whose reads succeed. A build without the
//! feature `engine-syntect` names no line syntax, so the rule never selects the
//! line engine there. See `examples/visible_line_colors.rs` for the workflow.

use std::collections::BTreeMap;
use std::mem;
use std::ops::Range;

use kvim_core::{PAGE_BYTES, TextBuffer};
use kvim_syntax::{CancellationSignal, HighlightFailure, HighlightSpan};

use crate::LanguageAdapter;

/// The `syntect` syntax of each language adapter that has one.
///
/// The key is the adapter identifier. The ten adapters without a `syntect`
/// syntax are missing, so a large file of such a language shows plain text.
const LINE_SYNTAXES: [(&str, &str); 15] = [
    ("bash", "Bourne Again Shell (bash)"),
    ("c", "C"),
    ("cpp", "C++"),
    ("css", "CSS"),
    ("go", "Go"),
    ("html", "HTML"),
    ("javascript", "JavaScript"),
    ("json", "JSON"),
    ("lua", "Lua"),
    ("markdown", "Markdown"),
    ("python", "Python"),
    ("rust", "Rust"),
    ("sql", "SQL"),
    ("xml", "XML"),
    ("yaml", "YAML"),
];

/// Returns the `syntect` syntax that colors the lines of one language.
///
/// A language without such a syntax, and a build without the feature
/// `engine-syntect`, return `None`.
///
/// # Examples
///
/// ```
/// # #[cfg(all(feature = "grammar-rust", feature = "engine-syntect"))] {
/// use std::path::Path;
///
/// use kvim_language::{LanguageRegistry, line_syntax};
///
/// let registry = LanguageRegistry::first_release();
/// let adapter = registry.adapter(Path::new("main.rs")).expect("the feature bundles Rust");
/// assert_eq!(line_syntax(adapter), Some("Rust"));
/// # }
/// ```
#[must_use]
pub fn line_syntax(adapter: &dyn LanguageAdapter) -> Option<&'static str> {
    if !cfg!(feature = "engine-syntect") {
        return None;
    }
    let id = adapter.id();
    LINE_SYNTAXES
        .iter()
        .find(|(adapter, _)| *adapter == id)
        .map(|(_, syntax)| *syntax)
}

/// The engine that colors one buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorEngine {
    /// The spans of the Tree-sitter analysis.
    Tree,
    /// The spans of the line engine for the visible lines.
    Lines,
    /// No colors.
    Plain,
}

/// The facts about one buffer that decide its color engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ColorFacts {
    /// Whether the buffer holds the paged storage of a large file.
    pub large: bool,
    /// The present size of the buffer text, in bytes.
    pub bytes: u64,
    /// The large-file threshold, `files.large_file_bytes`.
    pub threshold: u64,
    /// Whether the buffer holds an accepted Tree-sitter analysis.
    pub analysis: bool,
    /// Whether the first analysis was asked for at least the wait notice
    /// delay ago and has not arrived.
    pub late: bool,
    /// Whether the language has a line syntax, see [`line_syntax`].
    pub line_syntax: bool,
    /// Whether the line engine colors a large file, `files.large_file_colors`.
    pub large_file_colors: bool,
}

impl ColorFacts {
    /// Reports whether the buffer gets a Tree-sitter analysis.
    ///
    /// Only a whole file at or below the threshold does. A whole file whose
    /// analysis is late still parses, and its analysis replaces the line colors.
    #[must_use]
    pub const fn parses_tree(self) -> bool {
        !self.large && self.bytes <= self.threshold
    }

    /// Returns the engine whose spans the buffer shows.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_language::{ColorEngine, ColorFacts};
    ///
    /// let whole = ColorFacts {
    ///     large: false,
    ///     bytes: 1_000,
    ///     threshold: 20 << 20,
    ///     analysis: false,
    ///     late: false,
    ///     line_syntax: true,
    ///     large_file_colors: true,
    /// };
    /// assert_eq!(whole.engine(), ColorEngine::Tree);
    /// assert_eq!(ColorFacts { late: true, ..whole }.engine(), ColorEngine::Lines);
    /// assert_eq!(ColorFacts { large: true, ..whole }.engine(), ColorEngine::Lines);
    /// ```
    #[must_use]
    pub const fn engine(self) -> ColorEngine {
        if self.parses_tree() {
            if !self.analysis && self.late && self.line_syntax {
                return ColorEngine::Lines;
            }
            return ColorEngine::Tree;
        }
        if self.line_syntax && (self.large_file_colors || !self.large) {
            ColorEngine::Lines
        } else {
            ColorEngine::Plain
        }
    }
}

/// One kept parser state. A build without the engine keeps none.
#[cfg(feature = "engine-syntect")]
type Kept = kvim_syntax::LineState;
#[cfg(not(feature = "engine-syntect"))]
type Kept = std::convert::Infallible;

/// The kept parser states of one buffer, one before each page start that a
/// job passed.
///
/// Anchor: the structure of the file, one state for each page (D-022). The
/// key is the line in front of which the state stands.
#[derive(Clone, Debug, Default)]
pub struct LineStates {
    /// The syntax whose parser made the states.
    syntax: Option<&'static str>,
    kept: BTreeMap<usize, Kept>,
}

impl LineStates {
    /// Returns the number of kept states.
    #[must_use]
    pub fn len(&self) -> usize {
        self.kept.len()
    }

    /// Reports whether no state is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// Returns the lines in front of which a state is kept, in order.
    pub fn lines(&self) -> impl Iterator<Item = usize> + '_ {
        self.kept.keys().copied()
    }

    /// Drops each state that an edit from `first_line` on can change.
    ///
    /// A state in front of a line depends only on the lines above it, so the
    /// states up to `first_line` stay.
    pub fn edited(&mut self, first_line: usize) {
        let _later = self.kept.split_off(&first_line.saturating_add(1));
    }

    /// Drops every state.
    pub fn clear(&mut self) {
        self.kept.clear();
    }

    /// Adds the states of one job.
    ///
    /// The states of another syntax replace every kept state.
    pub fn merge(&mut self, found: Self) {
        if self.syntax != found.syntax {
            *self = found;
            return;
        }
        self.kept.extend(found.kept);
    }

    /// Returns the nearest state of `syntax` at or in front of `line`.
    fn nearest(&self, syntax: &str, line: usize) -> Option<(usize, Kept)> {
        if self.syntax != Some(syntax) {
            return None;
        }
        self.kept
            .range(..=line)
            .next_back()
            .map(|(line, state)| (*line, state.clone()))
    }
}

/// One line range of a job, with the nearest state above it.
#[cfg_attr(
    not(feature = "engine-syntect"),
    allow(dead_code, reason = "only the engine reads it")
)]
#[derive(Clone, Debug)]
struct JobRange {
    /// The lines that the job colors: the view and one screen on each side.
    walked: Range<usize>,
    nearest: Option<(usize, Kept)>,
}

/// One job of the line engine over the lines that the windows show.
///
/// The owner builds it on the event loop and runs it on a worker.
#[derive(Clone, Debug)]
pub struct LineColorRequest {
    syntax: &'static str,
    #[cfg_attr(
        not(feature = "engine-syntect"),
        allow(dead_code, reason = "only the engine reads it")
    )]
    ranges: Vec<JobRange>,
}

/// The colors of one [`LineColorRequest`].
#[derive(Clone, Debug, Default)]
pub struct LineColors {
    spans: Vec<HighlightSpan>,
    covered: Vec<Range<usize>>,
    states: LineStates,
}

impl LineColors {
    /// Returns the spans, in ascending line and byte order.
    #[must_use]
    pub fn spans(&self) -> &[HighlightSpan] {
        &self.spans
    }

    /// Returns the lines that the spans cover.
    #[must_use]
    pub fn covered(&self) -> &[Range<usize>] {
        &self.covered
    }

    /// Reports whether the spans cover every one of the named lines.
    #[must_use]
    pub fn covers(&self, lines: &[Range<usize>]) -> bool {
        lines
            .iter()
            .filter(|lines| lines.start < lines.end)
            .all(|wanted| {
                self.covered
                    .iter()
                    .any(|range| range.start <= wanted.start && wanted.end <= range.end)
            })
    }

    /// Takes the states that the job kept, for [`LineStates::merge`].
    #[must_use]
    pub fn take_states(&mut self) -> LineStates {
        mem::take(&mut self.states)
    }
}

impl LineColorRequest {
    /// Builds the job for the lines that the windows show.
    ///
    /// Each range of `shown` names zero-based lines, the end excluded. The job
    /// colors each range and one screen of the same height on each side, so a
    /// short scroll keeps its colors while the next job runs.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "engine-syntect")] {
    /// use kvim_core::TextBuffer;
    /// use kvim_language::{LineColorRequest, LineStates, NeverCancelled, SyntaxRole};
    ///
    /// let text = TextBuffer::from_text("fn one() {}\n/* a\n comment */\nfn two() {}\n");
    /// let states = LineStates::default();
    /// let request = LineColorRequest::new("Rust", &states, [2..3]);
    /// let colors = request.run(&text, &NeverCancelled).expect("nothing cancels");
    ///
    /// // The job parsed from the start of the file, so line 2 is a comment.
    /// let line_two: Vec<_> = colors.spans().iter().filter(|span| span.line == 2).collect();
    /// assert_eq!(line_two[0].role, SyntaxRole::Comment);
    /// assert!(colors.covers(&[2..3]));
    /// # }
    /// ```
    #[must_use]
    pub fn new(
        syntax: &'static str,
        states: &LineStates,
        shown: impl IntoIterator<Item = Range<usize>>,
    ) -> Self {
        let mut walked: Vec<Range<usize>> = shown
            .into_iter()
            .filter(|range| range.start < range.end)
            .map(|range| {
                let height = range.end - range.start;
                range.start.saturating_sub(height)..range.end.saturating_add(height)
            })
            .collect();
        walked.sort_by_key(|range| range.start);
        let mut joined: Vec<Range<usize>> = Vec::with_capacity(walked.len());
        for range in walked {
            match joined.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => joined.push(range),
            }
        }
        let ranges = joined
            .into_iter()
            .map(|walked| JobRange {
                nearest: states.nearest(syntax, walked.start),
                walked,
            })
            .collect();
        Self { syntax, ranges }
    }

    /// Returns the `syntect` syntax of the job.
    #[must_use]
    pub const fn syntax(&self) -> &'static str {
        self.syntax
    }

    /// Colors the lines of the job.
    ///
    /// The call blocks, so only a worker calls it. It asks `signal` before each
    /// line. A line that the text cannot read ends its range there, so a range
    /// at the end of a running load covers the lines in front of that line.
    ///
    /// # Errors
    ///
    /// Returns [`HighlightFailure::Cancelled`] when the signal reports a
    /// cancellation.
    pub fn run(
        self,
        text: &TextBuffer,
        signal: &dyn CancellationSignal,
    ) -> Result<LineColors, HighlightFailure> {
        engine::run(self, text, signal)
    }
}

/// Returns the byte offset of the start of one line.
#[cfg_attr(
    not(feature = "engine-syntect"),
    allow(dead_code, reason = "only the engine reads it")
)]
fn byte_of(text: &TextBuffer, line: usize) -> Option<usize> {
    let index = text.line_index(line).ok()?;
    let start = text.line_start(index).ok()?;
    Some(text.char_to_byte(start).ok()?.get())
}

/// Returns the page of the file that holds the start of one line.
#[cfg_attr(
    not(feature = "engine-syntect"),
    allow(dead_code, reason = "only the engine reads it")
)]
fn page_of(text: &TextBuffer, line: usize) -> Option<usize> {
    byte_of(text, line).map(|byte| byte / PAGE_BYTES)
}

#[cfg(feature = "engine-syntect")]
mod engine {
    //! The part of the jobs that needs the `syntect` engine.

    use std::ops::Range;
    use std::sync::OnceLock;

    use kvim_core::TextBuffer;
    use kvim_syntax::{
        CancellationSignal, HighlightFailure, LINE_CHARS_MAX, LineState, LineSyntax, LineSyntaxes,
    };

    use kvim_core::PAGE_BYTES;

    use super::{JobRange, LineColorRequest, LineColors, byte_of, page_of};

    /// Returns the bundled syntaxes. The first job decodes them on its worker.
    fn syntaxes() -> &'static LineSyntaxes {
        static SYNTAXES: OnceLock<LineSyntaxes> = OnceLock::new();
        SYNTAXES.get_or_init(LineSyntaxes::load)
    }

    pub(super) fn run(
        request: LineColorRequest,
        text: &TextBuffer,
        signal: &dyn CancellationSignal,
    ) -> Result<LineColors, HighlightFailure> {
        let mut colors = LineColors::default();
        colors.states.syntax = Some(request.syntax);
        let Some(syntax) = syntaxes().syntax(request.syntax) else {
            return Ok(colors);
        };
        let line_count = text.line_count();
        for range in request.ranges {
            let walked = range.walked.start.min(line_count)..range.walked.end.min(line_count);
            if walked.is_empty() {
                continue;
            }
            let (start, mut state) = start_of(&syntax, text, &range, walked.start);
            let end = color_range(
                &syntax,
                text,
                start,
                &walked,
                &mut state,
                &mut colors,
                signal,
            )?;
            if walked.start < end {
                colors.covered.push(walked.start..end);
            }
        }
        Ok(colors)
    }

    /// Returns the line and the state that one range parses from.
    ///
    /// A kept state in the page of the range start or in the page in front of
    /// it is near. The start of the file always has a fresh state. Without a
    /// near state the range starts at its first line with a fresh state.
    fn start_of(
        syntax: &LineSyntax<'_>,
        text: &TextBuffer,
        range: &JobRange,
        first: usize,
    ) -> (usize, LineState) {
        let page = page_of(text, first);
        let near = |line: usize| matches!((page, page_of(text, line)), (Some(page), Some(kept)) if kept + 1 >= page);
        if let Some((line, state)) = &range.nearest
            && near(*line)
        {
            return (*line, state.clone());
        }
        if near(0) {
            return (0, syntax.fresh_state());
        }
        (first, syntax.fresh_state())
    }

    /// Colors the lines from `start` to the end of `walked`, and returns the
    /// line in front of which the colors end.
    fn color_range(
        syntax: &LineSyntax<'_>,
        text: &TextBuffer,
        start: usize,
        walked: &Range<usize>,
        state: &mut LineState,
        colors: &mut LineColors,
        signal: &dyn CancellationSignal,
    ) -> Result<usize, HighlightFailure> {
        // The byte offset of each line follows from the line before it, so a
        // line costs no position conversion.
        let mut byte = byte_of(text, start);
        let mut page = byte.map(|byte| byte / PAGE_BYTES);
        for line in start..walked.end {
            if signal.is_cancelled() {
                return Err(HighlightFailure::Cancelled);
            }
            let this_page = byte.map(|byte| byte / PAGE_BYTES);
            if line > start && this_page != page {
                colors.states.kept.insert(line, state.clone());
            }
            page = this_page;
            let Ok(index) = text.line_index(line) else {
                return Ok(line);
            };
            // A line above the engine bound is never read as a whole.
            let Ok(chars) = text.line_len_chars(index) else {
                return Ok(line);
            };
            if chars > LINE_CHARS_MAX {
                *state = syntax.fresh_state();
                byte = byte_of(text, line + 1);
                continue;
            }
            let Ok(content) = text.line_text(index) else {
                return Ok(line);
            };
            byte = byte.map(|byte| byte + content.len() + 1);
            let Ok(number) = u32::try_from(line) else {
                // A span names its line in 32 bits, so a later line has none.
                let _spans = syntax.color_line(state, 0, &content);
                continue;
            };
            let spans = syntax.color_line(state, number, &content);
            if line >= walked.start {
                colors.spans.extend(spans);
            }
        }
        Ok(walked.end)
    }
}

#[cfg(not(feature = "engine-syntect"))]
mod engine {
    //! A build without the engine colors nothing.

    use kvim_core::TextBuffer;
    use kvim_syntax::{CancellationSignal, HighlightFailure};

    use super::{LineColorRequest, LineColors};

    pub(super) fn run(
        _request: LineColorRequest,
        _text: &TextBuffer,
        _signal: &dyn CancellationSignal,
    ) -> Result<LineColors, HighlightFailure> {
        Ok(LineColors::default())
    }
}

#[cfg(test)]
#[path = "line_colors_tests.rs"]
mod tests;
