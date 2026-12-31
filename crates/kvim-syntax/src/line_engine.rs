//! The `syntect` line engine, which colors one line at a time.
//!
//! The engine needs no syntax tree. It parses a line from the state after the
//! line before it, and that state is a small value that a consumer keeps, so
//! a consumer colors the visible lines of a large file without the rest of
//! the file (`docs/large-files.md`, D-046).
//!
//! The work is synchronous processor work, like the Tree-sitter path. A
//! consumer runs it on a bounded worker of its own. One line cannot be stopped
//! in the middle, so [`LineSyntax::color_lines`] asks the cancellation signal
//! before each line.

use syntect::parsing::{ParseState, ScopeStack, ScopeStackOp, SyntaxReference, SyntaxSet};

use crate::scope_role::ScopeTable;
use crate::{CancellationSignal, HighlightFailure, HighlightSpan};

/// The longest line that the engine colors, in characters.
///
/// Anchor: the widest row that a terminal reports (`docs/large-files.md`,
/// D-046). A longer line returns no span, and the state after it is fresh.
pub const LINE_CHARS_MAX: usize = 65_535;

/// The bundled syntaxes of the line engine and its scope table.
///
/// Loading decodes the packed syntax set that ships inside the crate, so a
/// consumer loads it once on a worker and shares it.
///
/// # Examples
///
/// ```
/// use kvim_syntax::{LineSyntaxes, SyntaxRole};
///
/// let syntaxes = LineSyntaxes::load();
/// let rust = syntaxes.syntax("Rust").expect("the set holds Rust");
/// let mut state = rust.fresh_state();
/// let spans = rust.color_line(&mut state, 0, "// A comment.");
///
/// assert_eq!(spans.len(), 1);
/// assert_eq!(spans[0].role, SyntaxRole::Comment);
/// ```
#[derive(Debug)]
pub struct LineSyntaxes {
    set: SyntaxSet,
    table: ScopeTable,
}

impl LineSyntaxes {
    /// Decodes the bundled syntax set.
    #[must_use]
    pub fn load() -> Self {
        Self {
            set: SyntaxSet::load_defaults_newlines(),
            table: ScopeTable::new(),
        }
    }

    /// Returns the syntax with one exact name, such as `Rust` or `JSON`.
    ///
    /// The language adapter of `kvim-language` names the syntax of each
    /// language.
    #[must_use]
    pub fn syntax(&self, name: &str) -> Option<LineSyntax<'_>> {
        let index = self
            .set
            .syntaxes()
            .iter()
            .position(|syntax| syntax.name == name)?;
        Some(LineSyntax {
            syntaxes: self,
            index,
        })
    }

    /// Returns the names of every bundled syntax.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.set
            .syntaxes()
            .iter()
            .map(|syntax| syntax.name.as_str())
    }
}

/// One syntax of a [`LineSyntaxes`] set.
#[derive(Clone, Copy, Debug)]
pub struct LineSyntax<'a> {
    syntaxes: &'a LineSyntaxes,
    index: usize,
}

/// The parser state after one line.
///
/// The value is owned and cheap to copy and to compare, so a consumer keeps
/// one for each page that a job passed. A state belongs to the syntax that
/// made it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineState {
    syntax: usize,
    parse: ParseState,
    scopes: ScopeStack,
}

impl<'a> LineSyntax<'a> {
    /// Returns the name of the syntax.
    #[must_use]
    pub fn name(&self) -> &'a str {
        &self.reference().name
    }

    fn reference(&self) -> &'a SyntaxReference {
        &self.syntaxes.set.syntaxes()[self.index]
    }

    /// Returns the state before the first line of a file.
    #[must_use]
    pub fn fresh_state(&self) -> LineState {
        LineState {
            syntax: self.index,
            parse: ParseState::new(self.reference()),
            scopes: ScopeStack::new(),
        }
    }

    /// Colors one line and moves the state past it.
    ///
    /// The line may end with its line break. A line above [`LINE_CHARS_MAX`]
    /// characters, or one that the syntax fails to parse, returns no span and
    /// leaves a fresh state. Each span names `line_index` and byte offsets
    /// inside the line.
    ///
    /// # Panics
    ///
    /// Panics when `state` belongs to another syntax.
    #[must_use]
    pub fn color_line(
        &self,
        state: &mut LineState,
        line_index: u32,
        line: &str,
    ) -> Vec<HighlightSpan> {
        assert_eq!(state.syntax, self.index, "the state belongs to this syntax");
        let line = line
            .strip_suffix('\n')
            .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
        if line.len() > LINE_CHARS_MAX && line.chars().count() > LINE_CHARS_MAX {
            *state = self.fresh_state();
            return Vec::new();
        }
        // The bundled syntaxes match the line break, so the parser sees it.
        let mut text = String::with_capacity(line.len() + 1);
        text.push_str(line);
        text.push('\n');
        let Ok(operations) = state.parse.parse_line(&text, &self.syntaxes.set) else {
            *state = self.fresh_state();
            return Vec::new();
        };
        let mut spans: Vec<HighlightSpan> = Vec::new();
        let mut start = 0;
        for (offset, operation) in operations.iter().chain([&(line.len(), NO_OPERATION)]) {
            let end = (*offset).min(line.len());
            if end > start {
                self.push_span(&mut spans, &state.scopes, line_index, line, start, end);
                start = end;
            }
            if state.scopes.apply(operation).is_err() {
                *state = self.fresh_state();
                return Vec::new();
            }
        }
        spans
    }

    /// Colors consecutive lines from one state.
    ///
    /// The signal is asked before each line. A cancelled call leaves the state
    /// after the last colored line, which stays a valid state to resume from.
    ///
    /// # Errors
    ///
    /// Returns [`HighlightFailure::Cancelled`] when the signal reports a
    /// cancellation.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_syntax::{LineSyntaxes, NeverCancelled, SyntaxRole};
    ///
    /// let syntaxes = LineSyntaxes::load();
    /// let rust = syntaxes.syntax("Rust").expect("the set holds Rust");
    /// let mut state = rust.fresh_state();
    /// let spans = rust
    ///     .color_lines(&mut state, 0, ["/* one", "two */"], &NeverCancelled)
    ///     .expect("nothing cancels");
    ///
    /// assert!(spans.iter().all(|span| span.role == SyntaxRole::Comment));
    /// assert_eq!(spans.last().map(|span| span.line), Some(1));
    /// ```
    pub fn color_lines<'l>(
        &self,
        state: &mut LineState,
        first_line: u32,
        lines: impl IntoIterator<Item = &'l str>,
        signal: &dyn CancellationSignal,
    ) -> Result<Vec<HighlightSpan>, HighlightFailure> {
        let mut spans = Vec::new();
        let mut line_index = first_line;
        for line in lines {
            if signal.is_cancelled() {
                return Err(HighlightFailure::Cancelled);
            }
            spans.extend(self.color_line(state, line_index, line));
            line_index = line_index
                .checked_add(1)
                .ok_or(HighlightFailure::MalformedRanges)?;
        }
        Ok(spans)
    }

    fn push_span(
        &self,
        spans: &mut Vec<HighlightSpan>,
        scopes: &ScopeStack,
        line_index: u32,
        line: &str,
        start: usize,
        end: usize,
    ) {
        let Some(role) = self.syntaxes.table.role(scopes, &line[start..end]) else {
            return;
        };
        // The line holds at most `LINE_CHARS_MAX` characters of four bytes.
        let start_byte = u32::try_from(start).expect("a colored line fits 32 bits");
        let end_byte = u32::try_from(end).expect("a colored line fits 32 bits");
        if let Some(last) = spans.last_mut()
            && last.role == role
            && last.end_byte == start_byte
        {
            last.end_byte = end_byte;
            return;
        }
        spans.push(HighlightSpan {
            line: line_index,
            start_byte,
            end_byte,
            role,
        });
    }
}

/// The operation that closes the last range of a line and changes nothing.
const NO_OPERATION: ScopeStackOp = ScopeStackOp::Noop;

#[cfg(test)]
#[path = "line_engine_tests.rs"]
mod tests;
