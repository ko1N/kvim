//! The language-neutral Tree-sitter analysis.
//! Adapted from ReviewGraph (MIT), src/analysis.rs.
//!
//! Nothing in this file names one language. The parse and the indent query both
//! read the catalog entry and the [`IndentRule`](super::IndentRule) that one
//! adapter supplies as data. A new language therefore needs one new adapter,
//! and no change here.
//!
//! The highlight walk itself belongs to `kvim-syntax`, which owns the grammar
//! catalog and the highlighter. This file keeps the parse, because the
//! editor also needs the syntax tree for the indent query and for the reuse
//! input of the next parse.

use std::ops::{ControlFlow, Range};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tree_sitter::{InputEdit, Node, ParseOptions, ParseState, Parser, Point, Tree};

use kvim_core::{CharPosition, TextBuffer, TextChange, TextRead};
use kvim_syntax::{Grammar, HighlightSpan, LanguageCatalogEntry, SyntaxHighlighter};

use super::LanguageAdapter;
use super::{
    Analysis, AnalysisError, AnalysisInput, IndentLevel, IndentRule, IndentScope, IndentSpan,
    SyntaxTree,
};

/// Parses one buffer version and collects its highlight spans.
///
/// The parse reuses the moved tree of the previous version when the caller
/// supplies one, so a small change does not reparse the complete buffer. The
/// highlight walk reads the same tree and parses nothing. An input that names
/// the lines of its windows walks the query over those lines alone, so an edit
/// of a large text costs no walk of the complete tree.
///
/// The caller owns `highlighter`, which keeps the compiled query of each
/// language that it served. One analysis runs at a time, so one highlighter
/// serves the editor.
pub(super) fn analyze<A>(
    adapter: &A,
    input: &AnalysisInput,
    highlighter: &mut SyntaxHighlighter,
    cancellation: &CancellationToken,
) -> Result<Analysis, AnalysisError>
where
    A: LanguageAdapter + ?Sized,
{
    let source = input.source();
    if cancellation.is_cancelled() {
        return Err(AnalysisError::Cancelled);
    }

    let entry = adapter.catalog();
    let tree = parse(entry.grammar(), source, input.previous_tree(), cancellation)?;
    if cancellation.is_cancelled() {
        return Err(AnalysisError::Cancelled);
    }
    // The highlighter reads the tree of the parse above, so one analysis
    // parses one time, and a small change parses only what it touched.
    let lines = input.lines.clone();
    let highlights = walk(
        entry,
        &tree,
        source,
        lines.as_deref(),
        highlighter,
        cancellation,
    )?;
    Ok(Analysis {
        revision: input.revision,
        source: Arc::clone(&input.source),
        tree: SyntaxTree(tree),
        highlights,
        indent: adapter.indent_rule(),
        catalog: entry,
        lines,
    })
}

/// Walks the highlight query over the complete tree, or over merged lines.
fn walk(
    entry: &'static LanguageCatalogEntry,
    tree: &Tree,
    source: &str,
    lines: Option<&[Range<usize>]>,
    highlighter: &mut SyntaxHighlighter,
    cancellation: &CancellationToken,
) -> Result<Vec<HighlightSpan>, AnalysisError> {
    let signal = || cancellation.is_cancelled();
    let Some(lines) = lines else {
        let highlighted = highlighter.highlight_tree(entry, tree, source, &signal)?;
        return Ok(highlighted.spans().to_vec());
    };
    let mut spans = Vec::new();
    // The ranges ascend and never touch, so the spans ascend too.
    for range in lines {
        let line = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        let shown = line(range.start)..line(range.end);
        let highlighted = highlighter.highlight_tree_lines(entry, tree, source, shown, &signal)?;
        spans.extend_from_slice(highlighted.spans());
    }
    Ok(spans)
}

/// Sorts line ranges, drops the empty ones, and joins the ones that touch.
///
/// Each open window adds one range, so the windows bound the list.
fn merged(lines: impl IntoIterator<Item = Range<usize>>) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = lines
        .into_iter()
        .filter(|range| range.start < range.end)
        .collect();
    ranges.sort_by_key(|range| range.start);
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match joined.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => joined.push(range),
        }
    }
    joined
}

impl AnalysisInput {
    /// Restricts the highlight walk to the lines that the windows show.
    ///
    /// Each range names zero-based lines, the end excluded. The spans of the
    /// result cover exactly these lines and equal the same lines of a walk
    /// over the complete tree. The parse still reads the complete text,
    /// because the tree serves the indent query and the next parse.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "grammar-rust")] {
    /// use std::path::Path;
    /// use std::sync::Arc;
    ///
    /// use kvim_core::TextBuffer;
    /// use kvim_language::{AnalysisInput, LanguageRegistry, SyntaxHighlighter};
    /// use tokio_util::sync::CancellationToken;
    ///
    /// let registry = LanguageRegistry::first_release();
    /// let adapter = registry.adapter(Path::new("main.rs")).expect("the feature bundles Rust");
    /// let buffer = TextBuffer::from_text("fn one() {}\nfn two() {}\nfn three() {}\n");
    /// let input = AnalysisInput::new(buffer.revision(), Arc::from(buffer.to_string()))
    ///     .showing([1..2]);
    /// let mut highlighter = SyntaxHighlighter::new();
    /// let cancellation = CancellationToken::new();
    /// let analysis = adapter
    ///     .analyze(&input, &mut highlighter, &cancellation)
    ///     .expect("the source is valid Rust");
    /// assert!(analysis.highlights().iter().all(|span| span.line == 1));
    /// assert!(analysis.covers(&[1..2]));
    /// assert!(!analysis.covers(&[2..3]));
    ///
    /// // A scroll walks the kept tree over the new lines and parses nothing.
    /// let scrolled = analysis
    ///     .showing([2..3], &mut highlighter, &cancellation)
    ///     .expect("the walk reads the kept tree");
    /// assert!(scrolled.highlights().iter().all(|span| span.line == 2));
    /// assert!(scrolled.covers(&[2..3]));
    /// # }
    /// ```
    #[must_use]
    pub fn showing(mut self, lines: impl IntoIterator<Item = Range<usize>>) -> Self {
        self.lines = Some(merged(lines));
        self
    }

    /// Returns the reuse tree of one input.
    fn previous_tree(&self) -> Option<&Tree> {
        self.previous.as_ref().map(|previous| &previous.0)
    }
}

impl Analysis {
    /// Returns the merged lines that the spans cover, or `None` when they
    /// cover the complete text.
    #[must_use]
    pub fn shown_lines(&self) -> Option<&[Range<usize>]> {
        self.lines.as_deref()
    }

    /// Reports whether the spans cover every one of the named lines.
    #[must_use]
    pub fn covers(&self, lines: &[Range<usize>]) -> bool {
        let Some(shown) = self.lines.as_deref() else {
            return true;
        };
        merged(lines.iter().cloned()).iter().all(|wanted| {
            shown
                .iter()
                .any(|range| range.start <= wanted.start && wanted.end <= range.end)
        })
    }

    /// Walks the kept tree over other lines of the same revision.
    ///
    /// The call parses nothing, so a scroll pays for the lines that it shows.
    /// The result keeps the revision, the tree, and the indent rule of this
    /// analysis, and its spans cover `lines` alone.
    ///
    /// # Errors
    ///
    /// Returns [`AnalysisError`] for a cancelled walk and for a malformed span.
    pub fn showing(
        &self,
        lines: impl IntoIterator<Item = Range<usize>>,
        highlighter: &mut SyntaxHighlighter,
        cancellation: &CancellationToken,
    ) -> Result<Self, AnalysisError> {
        let lines = merged(lines);
        let highlights = walk(
            self.catalog,
            &self.tree.0,
            &self.source,
            Some(&lines),
            highlighter,
            cancellation,
        )?;
        Ok(Self {
            revision: self.revision,
            source: Arc::clone(&self.source),
            tree: self.tree.clone(),
            highlights,
            indent: self.indent,
            catalog: self.catalog,
            lines: Some(lines),
        })
    }
}

/// Converts one change into the edit that moves the tree.
pub(super) fn input_edit(before: &TextBuffer, change: &TextChange) -> TextRead<InputEdit> {
    let start = change.range().start();
    let end = change.range().end();
    let start_byte = before.char_to_byte(start)?.get();
    let start_position = point(before, start)?;
    let replacement = change.replacement();
    Ok(InputEdit {
        start_byte,
        old_end_byte: before.char_to_byte(end)?.get(),
        new_end_byte: start_byte + replacement.len(),
        start_position,
        old_end_position: point(before, end)?,
        new_end_position: advanced(start_position, replacement),
    })
}

/// Returns the row and the byte column of one character position.
fn point(buffer: &TextBuffer, position: CharPosition) -> TextRead<Point> {
    let line = buffer.char_to_line(position)?;
    let line_start = buffer.char_to_byte(buffer.line_start(line)?)?.get();
    let column = buffer.char_to_byte(position)?.get() - line_start;
    Ok(Point::new(line.get(), column))
}

/// Returns the position that follows inserted text.
fn advanced(start: Point, text: &str) -> Point {
    match text.rfind('\n') {
        Some(index) => Point::new(
            start.row + text.bytes().filter(|byte| *byte == b'\n').count(),
            text.len() - index - 1,
        ),
        None => Point::new(start.row, start.column + text.len()),
    }
}

/// Parses the source with the grammar of one adapter.
fn parse(
    grammar: Grammar,
    source: &str,
    previous: Option<&Tree>,
    cancellation: &CancellationToken,
) -> Result<Tree, AnalysisError> {
    let mut parser = Parser::new();
    parser
        .set_language(&(grammar.language)())
        .map_err(|_| AnalysisError::ParserSetup)?;
    // The parser stops as soon as the callback reports cancellation, so a
    // superseded request releases its worker permit early.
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
            previous,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        )
        .ok_or_else(|| {
            if cancellation.is_cancelled() {
                AnalysisError::Cancelled
            } else {
                AnalysisError::ParseFailure
            }
        })
}

/// Returns the indent level of a new line at one byte offset.
///
/// The walk counts the enclosing indent scopes of the position. A closing
/// delimiter that follows the position closes the innermost scope, so the new
/// line loses that level again. Both the scope kinds and the delimiters are
/// adapter data, so the rule stays language-neutral.
pub(super) fn indent_level(
    tree: &Tree,
    rule: IndentRule,
    source: &str,
    byte: usize,
) -> Result<IndentLevel, AnalysisError> {
    if byte > source.len() || !source.is_char_boundary(byte) {
        return Err(AnalysisError::MalformedOutput);
    }
    // A node that no delimiter closes ends at the last token of its content.
    // A new line at the end of that content names a byte that the node no
    // longer holds, so `descendant_for_byte_range(byte, byte)` answers with
    // an outer node and the walk never reaches the node itself. Starting one
    // byte earlier names the character that ends the current line, so the
    // walk reaches that node and every ancestor. That earlier byte can fall
    // inside one multi-byte character; Tree-sitter reads bytes, not
    // characters, so the range still names the right character.
    let mut node = tree
        .root_node()
        .descendant_for_byte_range(byte.saturating_sub(1), byte);
    let mut levels: u16 = 0;
    while let Some(current) = node {
        if encloses(rule, current, byte) {
            levels = levels.saturating_add(1);
        }
        node = current.parent();
    }
    if closes_scope(rule, &source[byte..]) {
        levels = levels.saturating_sub(1);
    }
    Ok(IndentLevel::new(levels))
}

/// Reports whether one node is an indent scope that holds the position inside.
fn encloses(rule: IndentRule, node: Node<'_>, byte: usize) -> bool {
    rule.scopes
        .iter()
        .any(|&scope| scope.kind() == node.kind() && indent_range_holds(rule, scope, node, byte))
}

/// Reports whether the indent range of one scope holds the position.
///
/// Each span of [`IndentScope`] names one range:
///
/// - The whole span runs between the first and the last byte of the node and
///   holds neither end. A closing delimiter therefore ends the range, exactly
///   as a brace language expects.
/// - The until-body span ends where the named field starts, which keeps a scope
///   from indenting its own body a second time. A Nix `let_expression` spans
///   the attribute set after its `in` keyword, and that attribute set is an
///   indent scope of its own. A `let` that reached its own end would add one
///   level to every line of that body, and the last `};` of the file would take
///   two levels instead of one.
/// - The undelimited-body span runs from the end of the header through the last
///   byte of the node and holds both ends, because no delimiter follows the
///   body. A new line at the end of a Python suite therefore keeps the level of
///   that suite. The span opens a block for one of three reasons:
///   1. The body holds no statement yet, so the user is still typing the
///      header.
///   2. The body starts on a later row than the header, so the header already
///      opened a block.
///   3. The body reaches a later row than the header and carries no scope of
///      its own, so nothing else supplies its level. A YAML block scalar
///      (`a: |`) needs this reason: its value node starts on the header row,
///      but the scalar content follows on a later row, and the value carries
///      no indent scope of its own. A YAML flow collection (`a: [`) must not
///      take this reason, because its `flow_sequence` value is a scope in the
///      same rule and already supplies its own level; counting the header a
///      second time would double it. Reason 3 therefore reads the complete
///      scope table of the rule, not the value node alone, because avoiding a
///      doubled level is a property of the table.
fn indent_range_holds(rule: IndentRule, scope: IndentScope, node: Node<'_>, byte: usize) -> bool {
    match scope.span() {
        IndentSpan::Whole => node.start_byte() < byte && byte < node.end_byte(),
        IndentSpan::UntilBody(field) => {
            let end = node
                .child_by_field_name(field)
                .map_or(node.end_byte(), |body| body.start_byte());
            node.start_byte() < byte && byte < end
        }
        IndentSpan::UndelimitedBody(field) => {
            let Some(body) = node.child_by_field_name(field) else {
                return false;
            };
            // The sibling before the body is the token that ends the header,
            // which is the `:` of every Python suite.
            let header = body.prev_sibling();
            let header_end = header.map_or(node.start_byte(), |header| header.end_byte());
            let header_row = header.map_or(node.start_position().row, |header| {
                header.end_position().row
            });
            // A one-line suite such as `if a: x = 1` opens no indented block.
            // The row comes from the first statement of the body, never from
            // the body node, because a body node can start at the line break
            // and would then report the row of its own header.
            let opens_block = match body.named_child(0) {
                // The user has typed the header and nothing else.
                None => true,
                Some(first) => {
                    first.start_position().row > header_row
                        || (body.end_position().row > header_row
                            && !rule.scopes.iter().any(|s| s.kind() == first.kind()))
                }
            };
            opens_block && header_end <= byte && byte <= node.end_byte()
        }
    }
}

/// Reports whether the new line starts with a closing delimiter.
fn closes_scope(rule: IndentRule, rest: &str) -> bool {
    rest.trim_start_matches([' ', '\t'])
        .starts_with(rule.closing_delimiters)
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
