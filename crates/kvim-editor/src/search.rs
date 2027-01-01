//! Literal search over the buffer text.
//!
//! The first release matches literal text, not a regular expression. The query
//! holds one line, so a match never crosses a line terminator. The search is
//! deterministic: equal buffer text, equal query, and equal settings produce
//! equal matches in ascending order.
//!
//! No search keeps a list of matches, as in Neovim. A move to the next match
//! reads the lines from the cursor to that match and stops there. A window
//! asks for the matches of the lines that it shows. Thus an edit costs no
//! search work, and no match is out of reach.

use std::ops::{ControlFlow, Range};

use thiserror::Error;

use kvim_core::{CharPosition, LineIndex, SourceColumn, TextBuffer, TextRead};
use kvim_settings::{CaseSensitivity, SearchSettings};

/// A rejected search query.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum SearchError {
    /// The query holds no character.
    #[error("the search query is empty")]
    Empty,
    /// The query holds a line break.
    #[error("the search query holds a line break; one query matches inside one line")]
    MultipleLines,
}

/// The direction that one search moves through the buffer.
///
/// # Examples
///
/// ```
/// use kvim_editor::SearchDirection;
///
/// assert_eq!(SearchDirection::Forward.reversed(), SearchDirection::Backward);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchDirection {
    /// Move toward the end of the buffer.
    Forward,
    /// Move toward the start of the buffer.
    Backward,
}

impl SearchDirection {
    /// Returns the opposite direction, which the `N` command uses.
    #[must_use]
    pub const fn reversed(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }
}

/// The resolved case rule of one query.
///
/// The smart-case setting depends on the query, so the rule resolves once for
/// each search instead of once for each character.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatchCase {
    Sensitive,
    Insensitive,
}

/// One validated search query and the direction that opened it.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_editor::{SearchDirection, SearchQuery};
/// use kvim_settings::{CaseSensitivity, SearchSettings};
///
/// let buffer = TextBuffer::from_text("foo\nFoo\n");
///
/// // The default rule compares the case, as `/` does in Neovim.
/// let query = SearchQuery::new("foo", SearchDirection::Forward)
///     .expect("the query holds one short line");
/// assert_eq!(query.matches(&buffer, &SearchSettings::default()).unwrap().len(), 1);
///
/// // The smart-case rule ignores the case of a lowercase query.
/// let smart = SearchSettings {
///     case_sensitivity: CaseSensitivity::SmartCase,
///     ..SearchSettings::default()
/// };
/// assert_eq!(query.matches(&buffer, &smart).unwrap().len(), 2);
///
/// // One uppercase character makes a smart-case query compare the case.
/// let exact = SearchQuery::new("Foo", SearchDirection::Forward)
///     .expect("the query holds one short line");
/// assert_eq!(exact.matches(&buffer, &smart).unwrap().len(), 1);
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchQuery {
    text: String,
    direction: SearchDirection,
}

impl SearchQuery {
    /// Validates one query from the search prompt.
    ///
    /// # Errors
    ///
    /// Returns [`SearchError::Empty`] for a query without a character, and
    /// [`SearchError::MultipleLines`] for a query that holds a line break.
    ///
    /// The length has no limit (D-022). Neovim bounds a search pattern by
    /// memory only (D-007), and the query is prompt text or a word of the
    /// buffer.
    pub fn new(text: &str, direction: SearchDirection) -> Result<Self, SearchError> {
        if text.is_empty() {
            return Err(SearchError::Empty);
        }
        if text.contains('\n') || text.contains('\r') {
            return Err(SearchError::MultipleLines);
        }
        Ok(Self {
            text: text.to_owned(),
            direction,
        })
    }

    /// Returns the query text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the direction that opened the search.
    #[must_use]
    pub const fn direction(&self) -> SearchDirection {
        self.direction
    }

    /// Collects every match position, in ascending order.
    ///
    /// The call reads the complete text, so the terminal event loop never
    /// makes it. [`SearchQuery::find`] and [`SearchQuery::line_matches`] serve
    /// the editor. Matches may overlap, like Vim.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](kvim_core::NotResident) when a line is not
    /// resident.
    pub fn matches(
        &self,
        buffer: &TextBuffer,
        settings: &SearchSettings,
    ) -> TextRead<Vec<CharPosition>> {
        let mut scan = Scan::new(self, buffer, settings);
        let mut found = Vec::new();
        for index in 0..buffer.line_count() {
            let line = buffer
                .line_index(index)
                .expect("the loop counts the buffer lines");
            let mut columns = Vec::new();
            scan.each_column(line, |column| {
                columns.push(column);
                ControlFlow::Continue(())
            })?;
            for column in columns {
                found.push(scan_position(buffer, line, column)?);
            }
        }
        debug_assert!(
            found.windows(2).all(|pair| pair[0] < pair[1]),
            "the scan reads ascending lines and ascending columns"
        );
        Ok(found)
    }

    /// Returns the column of each match that starts in one line, in ascending
    /// order.
    ///
    /// A window calls this for each line that it shows, so the highlight of the
    /// matches costs the visible lines alone.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    /// use kvim_editor::{SearchDirection, SearchQuery};
    /// use kvim_settings::SearchSettings;
    ///
    /// let buffer = TextBuffer::from_text("one\nfoo foo\n");
    /// let query = SearchQuery::new("foo", SearchDirection::Forward)
    ///     .expect("the query holds one short line");
    /// let line = buffer.line_index(1).expect("the second line exists");
    /// let columns: Vec<usize> = query
    ///     .line_matches(&buffer, line, &SearchSettings::default())
    ///     .expect("every line is resident")
    ///     .into_iter()
    ///     .map(|column| column.get())
    ///     .collect();
    /// assert_eq!(columns, [0, 4]);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](kvim_core::NotResident) when the line is not
    /// resident.
    pub fn line_matches(
        &self,
        buffer: &TextBuffer,
        line: LineIndex,
        settings: &SearchSettings,
    ) -> TextRead<Vec<SourceColumn>> {
        let mut columns = Vec::new();
        Scan::new(self, buffer, settings).each_column(line, |column| {
            columns.push(column);
            ControlFlow::Continue(())
        })?;
        columns
            .into_iter()
            .map(|column| {
                Ok(buffer
                    .source_column(line, column)?
                    .expect("a match starts inside its line"))
            })
            .collect()
    }

    /// Returns the column of each match that starts in `columns` of one line,
    /// in ascending order.
    ///
    /// It reads only those columns and the rest of a match that starts in
    /// them, so a window marks the matches of a long line at the cost of its
    /// visible part (`docs/large-files.md`).
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    /// use kvim_editor::{SearchDirection, SearchQuery};
    /// use kvim_settings::SearchSettings;
    ///
    /// let buffer = TextBuffer::from_text("foo foo foo\n");
    /// let query = SearchQuery::new("foo", SearchDirection::Forward)
    ///     .expect("the query holds one short line");
    /// let line = buffer.line_index(0).expect("the first line exists");
    /// let columns: Vec<usize> = query
    ///     .part_matches(&buffer, line, 2..6, &SearchSettings::default())
    ///     .expect("every line is resident")
    ///     .into_iter()
    ///     .map(|column| column.get())
    ///     .collect();
    /// assert_eq!(columns, [4]);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](kvim_core::NotResident) when the columns are
    /// not resident.
    pub fn part_matches(
        &self,
        buffer: &TextBuffer,
        line: LineIndex,
        columns: Range<usize>,
        settings: &SearchSettings,
    ) -> TextRead<Vec<SourceColumn>> {
        let scan = Scan::new(self, buffer, settings);
        let tail = scan.needle_chars.len().saturating_sub(1);
        let text = buffer.line_part(line, columns.start..columns.end.saturating_add(tail))?;
        let mut found = Vec::new();
        scan.each_in(&text, |column| {
            if columns.start + column < columns.end {
                found.push(columns.start + column);
            }
            ControlFlow::Continue(())
        });
        found
            .into_iter()
            .map(|column| {
                Ok(buffer
                    .source_column(line, column)?
                    .expect("a match starts inside its line"))
            })
            .collect()
    }

    /// Returns the next match after a position, and wraps at the buffer limit.
    ///
    /// The scan starts at the line of the position and stops at the first
    /// match, so it reads the complete text only when no nearer match exists.
    /// Returns `None` when the buffer holds no match.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](kvim_core::NotResident) when the scan reaches a
    /// line that is not resident before it finds a match.
    pub fn find(
        &self,
        buffer: &TextBuffer,
        from: CharPosition,
        direction: SearchDirection,
        settings: &SearchSettings,
    ) -> TextRead<Option<CharPosition>> {
        let mut scan = Scan::new(self, buffer, settings);
        let found = scan.step(from, direction)?;
        debug_assert!(
            scan.lines_read <= buffer.line_count() + 1,
            "one move reads each line one time, and the first line two times"
        );
        Ok(found)
    }

    /// Returns the match that `repeat` moves from a position reach.
    ///
    /// The moves visit the matches in a cycle. As soon as the scan arrives at
    /// its first match again, it knows the number of matches, and it drops each
    /// complete round of the rest. Thus the call reads each line at most three
    /// times, for every count. Returns `None` when the buffer holds no match.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](kvim_core::NotResident) when the scan reaches a
    /// line that is not resident.
    pub fn find_nth(
        &self,
        buffer: &TextBuffer,
        from: CharPosition,
        direction: SearchDirection,
        repeat: usize,
        settings: &SearchSettings,
    ) -> TextRead<Option<CharPosition>> {
        let mut scan = Scan::new(self, buffer, settings);
        let found = scan.step_nth(from, direction, repeat)?;
        debug_assert!(
            scan.lines_read <= 3 * (buffer.line_count() + 1),
            "the moves read the text at most three times"
        );
        Ok(found)
    }

    /// Resolves the configured case rule against this query.
    ///
    /// The smart-case rule compares the case as soon as the query holds one
    /// uppercase character. See `docs/settings.md`.
    fn match_case(&self, settings: &SearchSettings) -> MatchCase {
        match settings.case_sensitivity {
            CaseSensitivity::Sensitive => MatchCase::Sensitive,
            CaseSensitivity::Insensitive => MatchCase::Insensitive,
            CaseSensitivity::SmartCase => {
                if self.text.chars().any(char::is_uppercase) {
                    MatchCase::Sensitive
                } else {
                    MatchCase::Insensitive
                }
            }
        }
    }
}

/// One scan of buffer lines for one query.
///
/// The scan counts the lines that it reads, so a test can state how much text
/// one search touched.
struct Scan<'a> {
    buffer: &'a TextBuffer,
    needle: &'a str,
    needle_chars: Vec<char>,
    case: MatchCase,
    lines_read: usize,
}

impl<'a> Scan<'a> {
    fn new(query: &'a SearchQuery, buffer: &'a TextBuffer, settings: &SearchSettings) -> Self {
        let needle_chars: Vec<char> = query.text.chars().collect();
        debug_assert!(
            !needle_chars.is_empty(),
            "the constructor rejects an empty query, so the window length is not zero"
        );
        Self {
            buffer,
            needle: &query.text,
            needle_chars,
            case: query.match_case(settings),
            lines_read: 0,
        }
    }

    /// Calls `visit` with the character column of each match that starts in
    /// one line, in ascending order, until `visit` breaks.
    fn each_column(
        &mut self,
        line: LineIndex,
        visit: impl FnMut(usize) -> ControlFlow<()>,
    ) -> TextRead<()> {
        self.lines_read += 1;
        let text = self.buffer.line_text(line)?;
        self.each_in(&text, visit);
        Ok(())
    }

    /// Calls `visit` with the character column of each match in `text`.
    fn each_in(&self, text: &str, visit: impl FnMut(usize) -> ControlFlow<()>) {
        let _ = match self.case {
            MatchCase::Sensitive => each_exact(text, self.needle, visit),
            MatchCase::Insensitive if text.is_ascii() && self.needle.is_ascii() => {
                each_ascii_folded(text.as_bytes(), self.needle.as_bytes(), visit)
            }
            MatchCase::Insensitive => each_folded(text, &self.needle_chars, visit),
        };
    }

    /// Returns the first match of one line at or after a column.
    fn first_from(&mut self, line: LineIndex, column_min: usize) -> TextRead<Option<usize>> {
        let mut found = None;
        self.each_column(line, |column| {
            if column < column_min {
                return ControlFlow::Continue(());
            }
            found = Some(column);
            ControlFlow::Break(())
        })?;
        Ok(found)
    }

    /// Returns the last match of one line before a column.
    fn last_before(&mut self, line: LineIndex, column_end: usize) -> TextRead<Option<usize>> {
        let mut found = None;
        self.each_column(line, |column| {
            if column >= column_end {
                return ControlFlow::Break(());
            }
            found = Some(column);
            ControlFlow::Continue(())
        })?;
        Ok(found)
    }

    /// Moves one match away from a position, and wraps at the buffer limit.
    ///
    /// The order of the lines is: the rest of the line of the position, each
    /// other line in the direction of the move, and then the part of the first
    /// line that the move started behind.
    fn step(
        &mut self,
        from: CharPosition,
        direction: SearchDirection,
    ) -> TextRead<Option<CharPosition>> {
        let buffer = self.buffer;
        let count = buffer.line_count();
        let start = buffer.char_to_line(from)?;
        let column = buffer.char_to_column(from)?.get();
        let line_at = |index: usize| {
            buffer
                .line_index(index % count)
                .expect("the remainder indexes a buffer line")
        };
        let found = match direction {
            SearchDirection::Forward => {
                let mut found = self
                    .first_from(start, column + 1)?
                    .map(|found| (start, found));
                for offset in 1..count {
                    if found.is_some() {
                        break;
                    }
                    let line = line_at(start.get() + offset);
                    found = self.first_from(line, 0)?.map(|found| (line, found));
                }
                match found {
                    Some(found) => Some(found),
                    None => self.first_from(start, 0)?.map(|found| (start, found)),
                }
            }
            SearchDirection::Backward => {
                let mut found = self.last_before(start, column)?.map(|found| (start, found));
                for offset in 1..count {
                    if found.is_some() {
                        break;
                    }
                    let line = line_at(start.get() + count - offset);
                    found = self
                        .last_before(line, usize::MAX)?
                        .map(|found| (line, found));
                }
                match found {
                    Some(found) => Some(found),
                    None => self
                        .last_before(start, usize::MAX)?
                        .map(|found| (start, found)),
                }
            }
        };
        found
            .map(|(line, column)| scan_position(buffer, line, column))
            .transpose()
    }

    /// Makes `repeat` moves and drops each complete round over the matches.
    fn step_nth(
        &mut self,
        from: CharPosition,
        direction: SearchDirection,
        repeat: usize,
    ) -> TextRead<Option<CharPosition>> {
        let mut position = from;
        let mut first = None;
        let mut step = 0;
        let mut left = repeat;
        while left > 0 {
            let Some(next) = self.step(position, direction)? else {
                return Ok(None);
            };
            position = next;
            step += 1;
            left -= 1;
            match first {
                None => first = Some(position),
                // The moves from the first match came back to it, so the
                // buffer holds `step - 1` matches. A complete round changes
                // nothing. The rest is shorter than one round, so the first
                // match does not come again.
                Some(seen) if seen == position => left %= step - 1,
                Some(_) => {}
            }
        }
        Ok(Some(position))
    }
}

/// Returns the buffer position of one match column.
fn scan_position(buffer: &TextBuffer, line: LineIndex, column: usize) -> TextRead<CharPosition> {
    let column = buffer
        .source_column(line, column)?
        .expect("a match starts inside its line");
    buffer.column_to_char(line, column)
}

/// Visits each match of a query that compares the case.
///
/// A match of valid UTF-8 text starts and ends at a character border, so the
/// scan compares bytes. It counts the characters in front of each match one
/// time.
fn each_exact(
    text: &str,
    needle: &str,
    mut visit: impl FnMut(usize) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let first_len = needle.chars().next().map_or(1, char::len_utf8);
    let mut from = 0;
    let mut counted_bytes = 0;
    let mut counted_chars = 0;
    while let Some(offset) = text[from..].find(needle) {
        let at = from + offset;
        counted_chars += text[counted_bytes..at].chars().count();
        counted_bytes = at;
        visit(counted_chars)?;
        // Matches may overlap, so the next one can start one character later.
        from = at + first_len;
    }
    ControlFlow::Continue(())
}

/// Visits each match of an ASCII query in an ASCII line, without the case.
///
/// Each byte is one character there, so the byte offset is the column.
fn each_ascii_folded(
    text: &[u8],
    needle: &[u8],
    mut visit: impl FnMut(usize) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Some(last_start) = text.len().checked_sub(needle.len()) else {
        return ControlFlow::Continue(());
    };
    let lower = needle[0].to_ascii_lowercase();
    let upper = needle[0].to_ascii_uppercase();
    for start in 0..=last_start {
        let byte = text[start];
        if (byte == lower || byte == upper)
            && text[start..start + needle.len()].eq_ignore_ascii_case(needle)
        {
            visit(start)?;
        }
    }
    ControlFlow::Continue(())
}

/// Visits each match of a query in a line with other characters, without the
/// case.
fn each_folded(
    text: &str,
    needle: &[char],
    mut visit: impl FnMut(usize) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let haystack: Vec<char> = text.chars().collect();
    let Some(last_start) = haystack.len().checked_sub(needle.len()) else {
        return ControlFlow::Continue(());
    };
    for start in 0..=last_start {
        if folded_equal_at(&haystack[start..], needle) {
            visit(start)?;
        }
    }
    ControlFlow::Continue(())
}

/// Compares the query against the start of a character window, without the
/// case.
///
/// The comparison runs over characters, never over bytes, so a multi-byte
/// character stays one position.
fn folded_equal_at(haystack: &[char], needle: &[char]) -> bool {
    haystack
        .iter()
        .zip(needle)
        .all(|(left, right)| left == right || left.to_lowercase().eq(right.to_lowercase()))
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
