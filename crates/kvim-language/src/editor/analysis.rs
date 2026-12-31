//! The language-neutral Tree-sitter analysis.
//! Adapted from ReviewGraph (MIT), src/analysis.rs.
//!
//! Nothing in this file names one language. The parse and the indent query both
//! read the catalog entry and the [`IndentRule`](super::IndentRule) that one
//! adapter supplies as data. A new language therefore needs one new adapter,
//! and no change here.
//!
//! The highlight walk itself belongs to `kvim-syntax`, which owns the grammar
//! catalog and the bounded highlighter. This file keeps the parse, because the
//! editor also needs the syntax tree for the indent query and for the reuse
//! input of the next parse.

use std::ops::ControlFlow;

use tokio_util::sync::CancellationToken;
use tree_sitter::{Node, ParseOptions, ParseState, Parser, Tree};

use kvim_syntax::{
    Grammar, HighlightLimits, Highlighted, LimitKind, SyntaxHighlighter, Truncation,
};

use super::LanguageAdapter;
use super::{
    ANALYSIS_DEPTH_MAX, ANALYSIS_HIGHLIGHT_SPANS_MAX, ANALYSIS_NODES_MAX,
    ANALYSIS_SOURCE_BYTES_MAX, Analysis, AnalysisError, AnalysisInput, BoundMeasure, IndentLevel,
    IndentRule, IndentScope, IndentSpan, analysis, enforce_count, previous_tree, validate_source,
};

/// Returns the bounds that one buffer analysis gives the highlighter.
///
/// The values repeat the analysis bounds of this crate, so a buffer keeps the
/// limits that `docs/language-services.md` records.
pub(super) fn buffer_limits() -> HighlightLimits {
    HighlightLimits::default()
        .with_source_bytes_max(ANALYSIS_SOURCE_BYTES_MAX)
        .with_parse_depth_max(ANALYSIS_DEPTH_MAX)
        .with_capture_depth_max(ANALYSIS_DEPTH_MAX)
        .with_spans_max(ANALYSIS_HIGHLIGHT_SPANS_MAX)
}

/// Parses one buffer version and collects its bounded highlight spans.
///
/// The parse reuses the moved tree of the previous version when the caller
/// supplies one, so a small change does not reparse the complete buffer. The
/// highlight walk reads the same tree and parses nothing.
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
    validate_source(source)?;
    if cancellation.is_cancelled() {
        return Err(AnalysisError::Cancelled);
    }

    let entry = adapter.catalog();
    let tree = parse(entry.grammar(), source, previous_tree(input), cancellation)?;
    if cancellation.is_cancelled() {
        return Err(AnalysisError::Cancelled);
    }
    enforce_count(
        tree.root_node().descendant_count(),
        ANALYSIS_NODES_MAX,
        BoundMeasure::Nodes,
    )?;

    // The highlighter reads the tree of the parse above, so one analysis
    // parses one time, and a small change parses only what it touched.
    let highlighted = highlighter
        .highlight_tree(entry, &tree, source, &buffer_limits(), &|| {
            cancellation.is_cancelled()
        })
        .map_err(AnalysisError::from)?;
    // The public facade truncates and names the bound that stopped it. The
    // editor publishes no partial buffer analysis, so a truncated result
    // renders plain text instead of highlighting the head of a file and
    // leaving its tail bare. See `docs/language-services.md`.
    if let Some(bounds) = rejected_truncation(&highlighted) {
        return Err(bounds);
    }
    Ok(analysis(
        input,
        tree,
        highlighted.spans().to_vec(),
        adapter.indent_rule(),
    ))
}

/// Returns the bounds failure of one truncated buffer analysis.
///
/// A buffer analysis carries spans alone, so a bound that stops the walk of the
/// syntax errors changes no published value and keeps the result. That walk
/// alone reports the parse depth.
fn rejected_truncation(highlighted: &Highlighted) -> Option<AnalysisError> {
    let Truncation::Truncated { limit } = highlighted.truncation() else {
        return None;
    };
    let (measure, bound) = match limit {
        LimitKind::Spans => (BoundMeasure::HighlightSpans, ANALYSIS_HIGHLIGHT_SPANS_MAX),
        LimitKind::CaptureDepth => (BoundMeasure::Depth, ANALYSIS_DEPTH_MAX),
        LimitKind::SourceBytes => (BoundMeasure::Bytes, ANALYSIS_SOURCE_BYTES_MAX),
        LimitKind::ParseDepth | LimitKind::ParserWork | LimitKind::SyntaxErrors => return None,
        _ => return None,
    };
    Some(AnalysisError::Bounds {
        measure,
        limit: bound,
        // The walk stopped at the bound, so the kept count names what the
        // analysis would have published.
        actual: highlighted.spans().len(),
    })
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
    let mut depth = 0;
    while let Some(current) = node {
        depth += 1;
        enforce_count(depth, ANALYSIS_DEPTH_MAX, BoundMeasure::Depth)?;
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
