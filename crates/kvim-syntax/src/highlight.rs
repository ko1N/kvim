//! The fragment highlighter.
//! Adapted from ReviewGraph (MIT), src/analysis.rs.
//!
//! [`SyntaxHighlighter`] owns one compiled query for each language that it has
//! highlighted. It parses a fragment one time, and it parses nothing for a
//! caller that passes its own tree to [`SyntaxHighlighter::highlight_tree`]. The
//! cache holds at most one query for each bundled language, and dropping the
//! highlighter releases every compiled query with it.
//!
//! [`SyntaxHighlighter::highlight`] is synchronous processor work. It creates
//! no task, reads no clock, and reaches no runtime. A consumer submits it to a
//! bounded worker of its own, and that scheduler owns the cancellation signal.
//!
//! `crates/kvim-syntax/examples/highlight.rs` is the dedicated example of this
//! feature. It highlights one Rust fragment and prints the role of each range.

use core::{fmt, iter};
use std::collections::HashSet;
use std::ops::{ControlFlow, Range};

use tree_sitter::{
    Node, ParseOptions, ParseState, Parser, Query, QueryCaptures, QueryCursor, StreamingIterator,
    Tree,
};

use crate::catalog::LanguageCatalogEntry;
use crate::role::{HighlightSpan, SyntaxRole, highlight_role};

/// One place where the grammar could not read the fragment.
///
/// A malformed fragment still carries spans, so a consumer paints what the
/// grammar did read and names the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyntaxError {
    /// The zero-based line of the first byte that the grammar could not read.
    pub line: u32,
    /// The first byte of the range inside the line.
    pub start_byte: u32,
    /// The byte after the range inside the line.
    pub end_byte: u32,
}

/// The complete result of one highlight request.
///
/// The value answers two questions at once: which ranges carry which meaning,
/// and where the grammar could not read the fragment.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "grammar-rust")] {
/// use kvim_syntax::{NeverCancelled, SyntaxHighlighter};
///
/// let entry = kvim_syntax::language("rust").expect("the feature bundles Rust");
/// let highlighted = SyntaxHighlighter::new()
///     .highlight(entry, "fn main() {}\n", &NeverCancelled)
///     .expect("the fragment is highlighted");
///
/// assert!(!highlighted.spans().is_empty());
/// assert!(highlighted.errors().is_empty(), "the grammar read the whole fragment");
///
/// let first = highlighted.spans()[0];
/// assert!(first.start_byte < first.end_byte, "a span covers at least one byte");
/// # }
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Highlighted {
    spans: Vec<HighlightSpan>,
    errors: Vec<SyntaxError>,
}

impl Highlighted {
    /// Returns the highlight spans, in ascending order.
    #[must_use]
    pub fn spans(&self) -> &[HighlightSpan] {
        &self.spans
    }

    /// Returns the places where the grammar could not read the fragment.
    ///
    /// The list is empty for a fragment that the grammar read completely.
    #[must_use]
    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }
}

/// A refused highlight request.
///
/// Every variant is a normal state. Highlighting is decoration, so a consumer
/// paints the fragment as plain text and keeps working.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HighlightFailure {
    /// This build bundles no grammar for the language.
    #[error("no bundled grammar supports the language")]
    UnsupportedLanguage,
    /// The grammar or its highlight query did not compile.
    #[error("the grammar could not be configured")]
    GrammarSetup,
    /// The parser returned no syntax tree.
    #[error("the parser did not return a syntax tree")]
    ParseFailure,
    /// The scheduler cancelled the request.
    #[error("the request was cancelled")]
    Cancelled,
    /// The grammar reported a range that the fragment does not hold, or a
    /// range that a span cannot name in 32-bit lines and columns.
    #[error("the grammar returned malformed ranges")]
    MalformedRanges,
}

/// A cancellation signal that the scheduler owns.
///
/// The highlighter asks the signal during parser and query work, so a
/// superseded request releases its worker early. The trait carries no runtime
/// and no clock, so a consumer can drive it from any scheduler.
///
/// # Examples
///
/// ```
/// use std::sync::atomic::{AtomicBool, Ordering};
///
/// use kvim_syntax::CancellationSignal;
///
/// let stop = AtomicBool::new(false);
/// let signal = || stop.load(Ordering::Relaxed);
/// assert!(!signal.is_cancelled());
/// stop.store(true, Ordering::Relaxed);
/// assert!(signal.is_cancelled());
/// ```
pub trait CancellationSignal {
    /// Reports whether the scheduler cancelled the request.
    fn is_cancelled(&self) -> bool;
}

impl<F> CancellationSignal for F
where
    F: Fn() -> bool,
{
    fn is_cancelled(&self) -> bool {
        self()
    }
}

/// A signal that never cancels.
///
/// A consumer without a scheduler passes this value, which keeps the bounds of
/// the request as the only stopping rule.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NeverCancelled;

impl CancellationSignal for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// One owned highlighter with a query cache.
///
/// Compiling one highlight query costs more than one parse, and the result
/// never changes, so the highlighter keeps the compiled query of each language
/// that it served. Dropping the highlighter releases every one of them.
///
/// The value is not shareable across threads by itself. A consumer that
/// highlights from several workers gives each worker its own highlighter, or
/// guards one behind its own lock.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "grammar-rust")] {
/// use kvim_syntax::{NeverCancelled, SyntaxHighlighter};
///
/// let mut highlighter = SyntaxHighlighter::new();
/// let entry = kvim_syntax::language("rust").expect("the feature bundles Rust");
/// let highlighted = highlighter
///     .highlight(entry, "fn main() {}\n", &NeverCancelled)
///     .expect("the fragment stays inside every bound");
///
/// assert!(!highlighted.spans().is_empty());
/// # }
/// ```
#[derive(Default)]
pub struct SyntaxHighlighter {
    /// The compiled query of each language that this highlighter served.
    ///
    /// The cache holds no more than one query for each bundled language, so
    /// it evicts nothing.
    cache: Vec<(&'static str, Query)>,
}

impl fmt::Debug for SyntaxHighlighter {
    /// Names the cached languages, because a compiled query prints nothing.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SyntaxHighlighter")
            .field(
                "cached",
                &self.cache.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl SyntaxHighlighter {
    /// Creates one highlighter with an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self { cache: Vec::new() }
    }

    /// Returns the number of compiled queries that the cache retains.
    #[must_use]
    pub fn cached_languages(&self) -> usize {
        self.cache.len()
    }

    /// Highlights one fragment of one language.
    ///
    /// The call is synchronous processor work. It creates no task and reads no
    /// clock. The caller runs it on a bounded worker of its own and owns the
    /// deadline and the cancellation signal.
    ///
    /// A malformed fragment is no failure: the grammar reads what it can, and
    /// the result carries the spans that it found beside the bounded syntax
    /// errors that name the rest.
    ///
    /// # Errors
    ///
    /// Returns [`HighlightFailure`] for a language that this build bundles no
    /// grammar for, a fragment above the source bound, a grammar that does not
    /// compile, a parse that returns no tree, a cancelled request, and a
    /// grammar that reports a range outside the fragment.
    pub fn highlight(
        &mut self,
        entry: &'static LanguageCatalogEntry,
        source: &str,
        cancellation: &dyn CancellationSignal,
    ) -> Result<Highlighted, HighlightFailure> {
        if cancellation.is_cancelled() {
            return Err(HighlightFailure::Cancelled);
        }

        let tree = parse(entry, source, cancellation)?;
        self.highlight_tree(entry, &tree, source, cancellation)
    }

    /// Highlights one fragment that the caller already parsed.
    ///
    /// The call parses nothing. A caller that keeps the syntax tree of a text,
    /// for example for an incremental parse after each edit, passes that tree
    /// and pays for the query walk alone. `tree` must be the tree of `source`
    /// in the grammar of `entry`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "grammar-rust")] {
    /// use kvim_syntax::{NeverCancelled, SyntaxHighlighter};
    ///
    /// let entry = kvim_syntax::language("rust").expect("the feature bundles Rust");
    /// let source = "fn main() {}\n";
    /// let mut parser = tree_sitter::Parser::new();
    /// parser
    ///     .set_language(&(entry.grammar().language)())
    ///     .expect("the grammar loads");
    /// let tree = parser.parse(source, None).expect("the parser returns a tree");
    ///
    /// let mut highlighter = SyntaxHighlighter::new();
    /// let from_tree = highlighter
    ///     .highlight_tree(entry, &tree, source, &NeverCancelled)
    ///     .expect("the fragment stays inside every bound");
    /// let from_text = highlighter
    ///     .highlight(entry, source, &NeverCancelled)
    ///     .expect("the fragment stays inside every bound");
    /// assert_eq!(from_tree, from_text);
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`HighlightFailure`] for a fragment above the source bound, a
    /// grammar that does not compile, a cancelled request, and a tree that
    /// names a range outside the fragment.
    pub fn highlight_tree(
        &mut self,
        entry: &'static LanguageCatalogEntry,
        tree: &Tree,
        source: &str,
        cancellation: &dyn CancellationSignal,
    ) -> Result<Highlighted, HighlightFailure> {
        if cancellation.is_cancelled() {
            return Err(HighlightFailure::Cancelled);
        }
        if tree.root_node().end_byte() > source.len() {
            return Err(HighlightFailure::MalformedRanges);
        }
        let errors = collect_errors(tree, source);

        let query = self.query(entry)?;
        let spans = collect_spans(query, tree, source, Window::whole(source), cancellation)?;

        Ok(Highlighted { spans, errors })
    }

    /// Highlights the lines of one range of a fragment that the caller parsed.
    ///
    /// The query walk visits only the nodes that touch the range, so an editor
    /// that shows a few screens of a large text pays for those screens and not
    /// for the complete tree. The spans and the syntax errors are exactly the
    /// ones of [`SyntaxHighlighter::highlight_tree`] whose line lies in
    /// `lines`. A range past the last line answers no span. `tree` must be the
    /// tree of `source` in the grammar of `entry`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "grammar-rust")] {
    /// use kvim_syntax::{NeverCancelled, SyntaxHighlighter};
    ///
    /// let entry = kvim_syntax::language("rust").expect("the feature bundles Rust");
    /// let source = "fn one() {}\nfn two() {}\nfn three() {}\n";
    /// let mut parser = tree_sitter::Parser::new();
    /// parser
    ///     .set_language(&(entry.grammar().language)())
    ///     .expect("the grammar loads");
    /// let tree = parser.parse(source, None).expect("the parser returns a tree");
    ///
    /// let mut highlighter = SyntaxHighlighter::new();
    /// let shown = highlighter
    ///     .highlight_tree_lines(entry, &tree, source, 1..2, &NeverCancelled)
    ///     .expect("the fragment stays inside every bound");
    /// let whole = highlighter
    ///     .highlight_tree(entry, &tree, source, &NeverCancelled)
    ///     .expect("the fragment stays inside every bound");
    /// let second: Vec<_> = whole.spans().iter().filter(|span| span.line == 1).copied().collect();
    /// assert_eq!(shown.spans(), second.as_slice());
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`HighlightFailure`] as [`SyntaxHighlighter::highlight_tree`]
    /// does.
    pub fn highlight_tree_lines(
        &mut self,
        entry: &'static LanguageCatalogEntry,
        tree: &Tree,
        source: &str,
        lines: Range<u32>,
        cancellation: &dyn CancellationSignal,
    ) -> Result<Highlighted, HighlightFailure> {
        if cancellation.is_cancelled() {
            return Err(HighlightFailure::Cancelled);
        }
        if tree.root_node().end_byte() > source.len() {
            return Err(HighlightFailure::MalformedRanges);
        }
        let Some(window) = Window::of_lines(source, lines.clone()) else {
            return Ok(Highlighted::default());
        };
        let mut errors = collect_errors(tree, source);
        errors.retain(|error| lines.contains(&error.line));

        let query = self.query(entry)?;
        let spans = collect_spans(query, tree, source, window, cancellation)?;

        Ok(Highlighted { spans, errors })
    }

    /// Returns the compiled query of one language, compiling it when needed.
    fn query(&mut self, entry: &'static LanguageCatalogEntry) -> Result<&Query, HighlightFailure> {
        if let Some(index) = self.cache.iter().position(|(id, _)| *id == entry.id()) {
            return Ok(&self.cache[index].1);
        }
        let query = compile(entry)?;
        self.cache.push((entry.id(), query));
        let last = self
            .cache
            .last()
            .expect("the push above left one entry in the cache");
        Ok(&last.1)
    }
}

/// Compiles the highlight query of one language.
///
/// The walk reads the highlight query alone. No bundled grammar carries an
/// injection query or a local-variable query.
fn compile(entry: &LanguageCatalogEntry) -> Result<Query, HighlightFailure> {
    let grammar = entry.grammar();
    let mut query = Query::new(&(grammar.language)(), grammar.highlights_query)
        .map_err(|_| HighlightFailure::GrammarSetup)?;
    disable_captures_without_a_role(&mut query);
    Ok(query)
}

/// Turns off every capture of one query that carries no role.
///
/// The walk keeps the last capture of one node and reads the role of that
/// capture alone. Several grammars mark one node twice, for example
/// `(comment) @comment @spell`, where the second name is a decoration marker of
/// another editor. The marker would take the place of the role and leave the
/// node plain, so the query turns every such capture off. A turned-off capture
/// never reaches a match, and the capture indices keep their order.
fn disable_captures_without_a_role(query: &mut Query) {
    let disabled: Vec<String> = query
        .capture_names()
        .iter()
        .filter(|name| highlight_role(name, &[]).is_none() && !name.is_empty())
        .map(|name| (*name).to_owned())
        .collect();
    for name in &disabled {
        query.disable_capture(name);
    }
}

/// Parses one fragment.
fn parse(
    entry: &LanguageCatalogEntry,
    source: &str,
    cancellation: &dyn CancellationSignal,
) -> Result<Tree, HighlightFailure> {
    let mut parser = Parser::new();
    parser
        .set_language(&(entry.grammar().language)())
        .map_err(|_| HighlightFailure::GrammarSetup)?;
    // The parser stops as soon as the callback reports a stop, so a superseded
    // request releases its worker early. The cancellation signal alone stops a
    // parse that runs without an end (D-023).
    let mut progress = |_: &ParseState| {
        if cancellation.is_cancelled() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let bytes = source.as_bytes();
    let mut read = |offset: usize, _| bytes.get(offset..).unwrap_or_default();
    parser
        .parse_with_options(
            &mut read,
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        )
        .ok_or_else(|| {
            if cancellation.is_cancelled() {
                HighlightFailure::Cancelled
            } else {
                HighlightFailure::ParseFailure
            }
        })
}

/// Collects the syntax errors of one parsed fragment.
///
/// The walk uses an explicit stack, so a deep tree never grows the call stack.
/// It descends only into a subtree that carries an error, so a fragment without
/// one costs a single node visit.
fn collect_errors(tree: &Tree, source: &str) -> Vec<SyntaxError> {
    let mut errors = Vec::new();
    let bytes = source.as_bytes();
    let mut lines = LineCursor::default();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if !node.has_error() {
            continue;
        }
        if node.is_error() || node.is_missing() {
            if let Some(error) = syntax_error(bytes, &mut lines, node.start_byte(), node.end_byte())
            {
                errors.push(error);
            }
            continue;
        }
        // The children push in reverse, so the walk reports the errors of one
        // fragment in ascending order.
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    errors
}

/// Returns one syntax error with line-relative byte columns.
fn syntax_error(
    source: &[u8],
    lines: &mut LineCursor,
    start: usize,
    end: usize,
) -> Option<SyntaxError> {
    if start > end || end > source.len() {
        return None;
    }
    lines.advance_to(source, start);
    let line = u32::try_from(lines.line).ok()?;
    let start_byte = u32::try_from(start - lines.line_start).ok()?;
    // A grammar error can span several lines. The report names its first line
    // and clips the range to that line, so a consumer paints one row.
    let line_end = source[start..end]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(end, |offset| start + offset);
    let end_byte = u32::try_from(line_end - lines.line_start).ok()?;
    Some(SyntaxError {
        line,
        start_byte,
        end_byte,
    })
}

/// One capture of the highlight query, copied out of the query cursor.
#[derive(Clone, Copy)]
struct Captured<'tree> {
    node: Node<'tree>,
    /// The index of the capture name in the query.
    name: u32,
    /// The identity of the match that holds the capture.
    owner: u32,
}

/// The captures of one query over one tree, with one capture of lookahead.
struct CaptureStream<'query, 'tree, 'source, 'options> {
    captures: QueryCaptures<'query, 'tree, 'options, &'source [u8], &'source [u8]>,
    /// The matches that a later pattern replaced. The stream drops each
    /// further capture of such a match. The number of captures of one tree
    /// bounds the set.
    replaced: HashSet<u32>,
    ahead: Option<Option<Captured<'tree>>>,
}

impl<'tree> CaptureStream<'_, 'tree, '_, '_> {
    /// Returns the next capture and keeps it in the stream.
    fn peek(&mut self) -> Option<Captured<'tree>> {
        if let Some(ahead) = self.ahead {
            return ahead;
        }
        let pulled = self.pull();
        self.ahead = Some(pulled);
        pulled
    }

    /// Returns the next capture and removes it from the stream.
    fn take(&mut self) -> Option<Captured<'tree>> {
        let taken = self.peek();
        self.ahead = None;
        taken
    }

    fn pull(&mut self) -> Option<Captured<'tree>> {
        loop {
            let (found, index) = self.captures.next()?;
            if self.replaced.contains(&found.id()) {
                continue;
            }
            let capture = found.captures().get(*index)?;
            return Some(Captured {
                node: capture.node,
                name: capture.index,
                owner: found.id(),
            });
        }
    }
}

/// Collects the highlight spans of one parsed fragment.
///
/// The walk runs the highlight query over the tree that the caller parsed, so
/// it parses nothing. The captures arrive in ascending order. A capture stays
/// active to the end of its node, and the innermost active capture decides the
/// role of a range. When several patterns capture one node, the last pattern
/// wins, and the other captures of a replaced match leave the walk. These
/// rules are the rules of `tree-sitter-highlight`, whose walk this function
/// replaced, because that crate parses the text again for each request.
///
/// The walk paints only the bytes of `window`. The query cursor visits only
/// the nodes that touch it, so a window of a few lines costs a few lines.
fn collect_spans(
    query: &Query,
    tree: &Tree,
    source: &str,
    window: Window,
    cancellation: &dyn CancellationSignal,
) -> Result<Vec<HighlightSpan>, HighlightFailure> {
    let names = query.capture_names();
    let bytes = source.as_bytes();
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(window.start..window.end);
    let mut stream = CaptureStream {
        captures: cursor.captures(query, tree.root_node(), bytes),
        replaced: HashSet::new(),
        ahead: None,
    };

    let mut walk = SpanWalk {
        bytes,
        names,
        spans: Vec::new(),
        active: Vec::new(),
        lines: LineCursor {
            position: window.start,
            line: window.line,
            line_start: window.start,
        },
        painted: window.start,
        limit: window.end,
    };
    loop {
        if cancellation.is_cancelled() {
            return Err(HighlightFailure::Cancelled);
        }
        // A capture that starts at the end of the window paints nothing
        // inside it, so the walk ends as if no capture were left.
        let Some(next) = stream
            .peek()
            .filter(|next| next.node.start_byte() < window.end)
        else {
            // No capture is left, so each active capture ends in turn.
            let Some(end) = walk.active.last().map(|(end, _)| *end) else {
                break;
            };
            walk.paint_to(end)?;
            walk.active.pop();
            continue;
        };
        let start = next.node.start_byte();
        if let Some(end) = walk.active.last().map(|(end, _)| *end)
            && end <= start
        {
            walk.paint_to(end)?;
            walk.active.pop();
            continue;
        }
        let mut capture = next;
        let _ = stream.take();
        // A later pattern for the same node replaces the earlier one.
        while let Some(following) = stream.peek() {
            if following.node != capture.node {
                break;
            }
            let _ = stream.take();
            stream.replaced.insert(capture.owner);
            capture = following;
        }
        walk.paint_to(start)?;
        walk.active.push((capture.node.end_byte(), capture.name));
    }
    Ok(walk.spans)
}

/// The state of one span walk.
struct SpanWalk<'a> {
    bytes: &'a [u8],
    names: &'a [&'a str],
    spans: Vec<HighlightSpan>,
    /// The end byte and the capture name of each active capture, innermost
    /// last.
    active: Vec<(usize, u32)>,
    lines: LineCursor,
    /// The byte offset up to which the walk painted the fragment.
    painted: usize,
    /// The byte offset after the last byte that the walk paints.
    limit: usize,
}

/// The bytes of a fragment that one walk paints.
#[derive(Clone, Copy, Debug)]
struct Window {
    /// The first byte, which starts a line.
    start: usize,
    /// The byte after the last painted byte.
    end: usize,
    /// The zero-based line that starts at [`Window::start`].
    line: usize,
}

impl Window {
    /// Returns the window of the complete fragment.
    const fn whole(source: &str) -> Self {
        Self {
            start: 0,
            end: source.len(),
            line: 0,
        }
    }

    /// Returns the window of one line range, or `None` for an empty range and
    /// for a range that starts past the last line.
    ///
    /// The scan counts the line ends up to the end of the range, which costs
    /// far less than the query walk over the nodes before the range.
    fn of_lines(source: &str, lines: Range<u32>) -> Option<Self> {
        let first = usize::try_from(lines.start).ok()?;
        let after = usize::try_from(lines.end).ok()?;
        if first >= after {
            return None;
        }
        let bytes = source.as_bytes();
        let mut starts = iter::once(0).chain(
            bytes
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'\n')
                .map(|(index, _)| index + 1),
        );
        let start = starts.nth(first)?;
        if start >= bytes.len() && first > 0 {
            // The text ends with a line end, and the line after it is empty.
            return None;
        }
        let end = starts.nth(after - first - 1).unwrap_or(bytes.len());
        Some(Self {
            start,
            end,
            line: first,
        })
    }
}

impl SpanWalk<'_> {
    /// Paints the range from the painted offset to `end` in the role of the
    /// innermost active capture that carries one.
    ///
    /// Returns [`HighlightFailure::MalformedRanges`] for a range that a span
    /// cannot name.
    fn paint_to(&mut self, end: usize) -> Result<(), HighlightFailure> {
        if end > self.bytes.len() {
            return Err(HighlightFailure::MalformedRanges);
        }
        let end = end.min(self.limit);
        if self.painted >= end {
            return Ok(());
        }
        let start = self.painted;
        self.painted = end;
        let text = &self.bytes[start..end];
        let Some(role) = self.active.iter().rev().find_map(|(_, name)| {
            self.names
                .get(*name as usize)
                .and_then(|name| highlight_role(name, text))
        }) else {
            return Ok(());
        };
        push_spans(
            self.bytes,
            &mut self.lines,
            start,
            end,
            role,
            &mut self.spans,
        )
    }
}

/// Splits one source range into per-line spans with byte columns.
fn push_spans(
    source: &[u8],
    lines: &mut LineCursor,
    start: usize,
    end: usize,
    role: SyntaxRole,
    spans: &mut Vec<HighlightSpan>,
) -> Result<(), HighlightFailure> {
    lines.advance_to(source, start);
    let mut segment_start = start;
    while segment_start < end {
        let segment_end = source[segment_start..end]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(end, |offset| segment_start + offset);
        if segment_start < segment_end {
            let (Ok(line), Ok(start_byte), Ok(end_byte)) = (
                u32::try_from(lines.line),
                u32::try_from(segment_start - lines.line_start),
                u32::try_from(segment_end - lines.line_start),
            ) else {
                return Err(HighlightFailure::MalformedRanges);
            };
            spans.push(HighlightSpan {
                line,
                start_byte,
                end_byte,
                role,
            });
        }
        if segment_end == end {
            break;
        }
        segment_start = segment_end + 1;
        lines.advance_to(source, segment_start);
    }
    Ok(())
}

/// The line and the line start of the last visited byte offset.
///
/// The highlighter reports ascending ranges, so one forward walk over the
/// fragment converts every range. A scan from the start for each range would
/// cost the square of the fragment length.
#[derive(Debug, Default)]
struct LineCursor {
    /// The byte offset that the cursor already counted.
    position: usize,
    /// The zero-based line of [`LineCursor::position`].
    line: usize,
    /// The byte offset at which that line starts.
    line_start: usize,
}

impl LineCursor {
    /// Moves the cursor forward to one byte offset.
    fn advance_to(&mut self, source: &[u8], byte: usize) {
        let end = byte.min(source.len());
        if end < self.position {
            // An error walk and a span walk each start at the beginning, so a
            // cursor that a caller reuses restarts instead of moving back.
            self.position = 0;
            self.line = 0;
            self.line_start = 0;
        }
        for (offset, value) in source[self.position..end].iter().enumerate() {
            if *value == b'\n' {
                self.line += 1;
                self.line_start = self.position + offset + 1;
            }
        }
        self.position = end;
    }
}

#[cfg(test)]
#[path = "highlight_tests.rs"]
mod tests;
