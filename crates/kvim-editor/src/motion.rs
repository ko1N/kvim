//! The cursor motions of the first release.
//!
//! Every motion clamps to the buffer limits, so a count past the first or the
//! last line stops at that line instead of failing. A horizontal motion sets the
//! preferred column. A vertical motion keeps it. See `docs/input-actions.md`.

use kvim_core::{CharPosition, LineIndex, TextBuffer, TextRead};

use super::cursor::{ColumnLimit, Cursor, PreferredColumn};
use super::grapheme;
use super::text_object::{CharReader, Delimiter, DelimiterShape};

/// The character class that the word motions compare.
///
/// Vim moves over runs of one class. A run of word characters, a run of
/// punctuation, and a run of blanks are three separate words, so `w` stops
/// between `foo` and `.` in `foo.bar`.
///
/// A word character is a letter, a digit, or the underscore. The rule follows
/// the reference Vim `iskeyword` default, and it accepts every Unicode letter
/// and digit, so a word motion crosses a multi-byte word as one run.
///
/// # Examples
///
/// ```
/// use kvim_editor::CharClass;
///
/// assert_eq!(CharClass::of('a'), CharClass::Word);
/// assert_eq!(CharClass::of('_'), CharClass::Word);
/// assert_eq!(CharClass::of('ß'), CharClass::Word);
/// assert_eq!(CharClass::of('.'), CharClass::Punctuation);
/// assert_eq!(CharClass::of('\t'), CharClass::Blank);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CharClass {
    /// A space, a tab, or another whitespace character.
    Blank,
    /// A letter, a digit, or the underscore.
    Word,
    /// Any other visible character.
    Punctuation,
}

impl CharClass {
    /// Returns the class of one character.
    #[must_use]
    pub fn of(character: char) -> Self {
        if character.is_whitespace() {
            Self::Blank
        } else if character.is_alphanumeric() || character == '_' {
            Self::Word
        } else {
            Self::Punctuation
        }
    }
}

/// Moves the cursor left, and stops at the first column of the line.
///
/// The count names grapheme clusters, so one step passes a letter and every
/// combining mark that belongs to it.
pub(super) fn move_left(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    let column = grapheme::column_left(buffer, cursor.line(), cursor.column().get(), count)?;
    Cursor::clamped(buffer, cursor.line().get(), column, limit)
}

/// Moves the cursor right, and stops at the last column of the line.
///
/// The count names grapheme clusters, exactly as [`move_left`] does.
pub(super) fn move_right(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    let column = grapheme::column_right(buffer, cursor.line(), cursor.column().get(), count)?;
    Cursor::clamped(buffer, cursor.line().get(), column, limit)
}

/// Moves the cursor down, and keeps the preferred column.
pub(super) fn move_down(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    rows: usize,
) -> TextRead<Cursor> {
    let line = cursor.line().get().saturating_add(rows);
    move_to_line_keeping_column(buffer, cursor, limit, line)
}

/// Moves the cursor up, and keeps the preferred column.
pub(super) fn move_up(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    rows: usize,
) -> TextRead<Cursor> {
    let line = cursor.line().get().saturating_sub(rows);
    move_to_line_keeping_column(buffer, cursor, limit, line)
}

/// Moves the cursor to the first column of its line.
pub(super) fn move_first_column(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
) -> TextRead<Cursor> {
    Cursor::clamped(buffer, cursor.line().get(), 0, limit)
}

/// Moves the cursor to the first non-blank character of its line.
pub(super) fn move_first_non_blank(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
) -> TextRead<Cursor> {
    let column = first_non_blank_column(buffer, cursor.line())?;
    Cursor::clamped(buffer, cursor.line().get(), column, limit)
}

/// Moves the cursor to the end of its line, or to the end of a later line.
///
/// The motion selects [`PreferredColumn::LineEnd`], so later vertical movement
/// stays at the end of every line.
pub(super) fn move_line_end(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    debug_assert!(count > 0, "the resolver rejects a zero count");
    let line = cursor.line().get().saturating_add(count - 1);
    Cursor::clamped_with_preferred(buffer, line, usize::MAX, PreferredColumn::LineEnd, limit)
}

/// Moves the cursor to the last non-blank character of its line, or of a later
/// line.
///
/// `g_` and `$` differ only when a line ends with blanks: `$` reaches the last
/// column, and this motion reaches the last visible character. The motion keeps
/// the reached column as the preferred column, so later vertical movement
/// returns to it instead of following the line end.
pub(super) fn move_last_non_blank(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    debug_assert!(count > 0, "the resolver rejects a zero count");
    let line = cursor.line().get().saturating_add(count - 1);
    let clamped = line.min(buffer.line_count() - 1);
    let index = buffer
        .line_index(clamped)
        .expect("the clamp keeps the line index inside the buffer");
    Cursor::clamped(
        buffer,
        clamped,
        last_non_blank_column(buffer, index)?,
        limit,
    )
}

/// Moves the cursor to the bracket that matches the pair at or after it.
///
/// Returns `None` when the line of the cursor holds no bracket at or after it,
/// or when the found bracket has no partner inside the scan bound. The caller
/// then changes nothing, as it does for a text object that finds no pair.
///
/// A count repeats the jump, which is the rule for every motion of
/// `docs/input-actions.md`. A jump that finds no further match ends the
/// repetition at the last matched bracket.
pub(super) fn move_matching_bracket(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Option<Cursor>> {
    debug_assert!(count > 0, "the resolver rejects a zero count");
    let start = cursor.position(buffer)?;
    let mut position = start;
    let mut matched = None;
    let mut left = count;
    let mut step = 0;
    while left > 0 {
        let Some(next) = matching_bracket(buffer, position)? else {
            break;
        };
        position = next;
        matched = Some(next);
        step += 1;
        left -= 1;
        // A jump that comes back to the first position has run one complete
        // cycle of `step` jumps. The rest is shorter than one cycle.
        if next == start {
            left %= step;
        }
    }
    matched
        .map(|position| Cursor::at_position(buffer, position, limit))
        .transpose()
}

/// Returns the bracket that matches the pair at or after one position.
///
/// The search first reads the line of `from` forward for the first character of
/// [`Delimiter::MATCH_PAIRS`], so a `%` before a bracket jumps to the partner of
/// that bracket, as the reference Vim does. It then walks the buffer toward the
/// partner and counts the nested pairs of the same delimiter, so an inner pair
/// never ends the walk.
///
/// The walk crosses lines and stops at the buffer ends, as the scan of the
/// bracket text objects does, because both read the same nesting.
///
/// The search reads text alone. This crate holds no comment and no string
/// region, so a bracket inside a comment or a string literal matches like every
/// other bracket.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_editor::matching_bracket;
/// use kvim_settings::FileSettings;
///
/// let buffer = TextBuffer::from_text("call(alpha)\n", kvim_core::BufferBytesMax::default())
///     .expect("the text is small");
/// let start = buffer.char_position(0).expect("the buffer holds the position");
/// // The cursor stands before the pair, so the search finds `(` first.
/// let found = matching_bracket(&buffer, start).expect("every line is resident");
/// assert_eq!(found.map(|found| found.get()), Some(10));
/// ```
pub fn matching_bracket(buffer: &TextBuffer, from: CharPosition) -> TextRead<Option<CharPosition>> {
    let line = buffer.char_to_line(from)?;
    let line_start = buffer.line_start(line)?.get();
    let column = from.get() - line_start;
    let Some((offset, pair)) = buffer
        .line_text(line)?
        .chars()
        .enumerate()
        .skip(column)
        .find_map(|(index, character)| BracketPair::of(character).map(|pair| (index, pair)))
    else {
        return Ok(None);
    };

    let mut reader = CharReader::new(buffer);
    let position = line_start + offset;
    let matched = match pair.side {
        BracketSide::Open => {
            reader.scan_forward(buffer.len_chars(), position + 1, pair.open, pair.close)?
        }
        BracketSide::Close => match position.checked_sub(1) {
            Some(before) => reader.scan_backward(before, pair.open, pair.close)?,
            None => None,
        },
    };
    Ok(matched.and_then(|matched| buffer.char_position(matched).ok()))
}

/// Which end of its pair one bracket character names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BracketSide {
    /// The character opens the pair, so the partner follows it.
    Open,
    /// The character closes the pair, so the partner precedes it.
    Close,
}

/// One bracket character resolved against the delimiter table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BracketPair {
    open: char,
    close: char,
    side: BracketSide,
}

impl BracketPair {
    /// Returns the pair of one character, or `None` when it is no bracket.
    fn of(character: char) -> Option<Self> {
        Delimiter::MATCH_PAIRS.iter().find_map(|delimiter| {
            let DelimiterShape::Balanced { open, close } = delimiter.shape() else {
                debug_assert!(false, "Delimiter::MATCH_PAIRS names balanced pairs only");
                return None;
            };
            let side = if character == open {
                BracketSide::Open
            } else if character == close {
                BracketSide::Close
            } else {
                return None;
            };
            Some(Self { open, close, side })
        })
    }
}

/// Moves the cursor to the first non-blank character of one line.
///
/// The `gg` and `G` motions use this rule.
pub(super) fn move_to_line(
    buffer: &TextBuffer,
    limit: ColumnLimit,
    line: usize,
) -> TextRead<Cursor> {
    let clamped = line.min(buffer.line_count() - 1);
    let index = buffer
        .line_index(clamped)
        .expect("the clamp keeps the line index inside the buffer");
    Cursor::clamped(
        buffer,
        clamped,
        first_non_blank_column(buffer, index)?,
        limit,
    )
}

/// Moves the cursor to the start of the next word.
pub(super) fn move_next_word_start(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    repeat_walk(buffer, cursor, limit, count, WordWalker::next_word_start)
}

/// Moves the cursor to the start of the previous word.
pub(super) fn move_previous_word_start(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    repeat_walk(
        buffer,
        cursor,
        limit,
        count,
        WordWalker::previous_word_start,
    )
}

/// Returns the end of an operator range over `w`.
///
/// The last step of the count stops at a line end, so `dw` on the last word of a
/// line keeps the line break. The plain `w` motion stops on the last character
/// of the line instead, because Normal mode holds the cursor on a character, so
/// an operator needs its own end.
///
/// The returned cursor can stand after the last character of its line, which
/// an exclusive range needs to reach that character.
pub(super) fn operator_next_word_start(
    buffer: &TextBuffer,
    cursor: Cursor,
    count: usize,
) -> TextRead<Cursor> {
    let mut walker = WordWalker::new(buffer);
    let mut position = walker.position_of(cursor)?;
    for step in 1..=count {
        let stop = if step == count {
            WalkStop::LineEnd
        } else {
            WalkStop::WordStart
        };
        let next = walker.next_word_start_until(position, stop)?;
        if next == position {
            break;
        }
        position = next;
    }
    let column = walker.column_of(position)?;
    Cursor::clamped(
        buffer,
        position.line,
        column,
        ColumnLimit::AfterLastCharacter,
    )
}

/// Returns the inclusive end of `cw` on a non-blank character.
///
/// The change ends at a word end, as `ce` does. It differs on the last
/// character of a word: that character already ends the first word.
pub(super) fn operator_change_word_end(
    buffer: &TextBuffer,
    cursor: Cursor,
    count: usize,
) -> TextRead<Cursor> {
    let mut walker = WordWalker::new(buffer);
    let mut position = walker.position_of(cursor)?;
    let class = walker.class_at(position)?;
    let at_word_end = match walker.next(position)? {
        Some(next) => next.line != position.line || walker.class_at(next)? != class,
        None => true,
    };
    for _ in usize::from(at_word_end)..count {
        let next = walker.next_word_end(position)?;
        if next == position {
            break;
        }
        position = next;
    }
    let column = walker.column_of(position)?;
    Cursor::clamped(
        buffer,
        position.line,
        column,
        ColumnLimit::AfterLastCharacter,
    )
}

/// Reports whether the cursor stands on a blank character.
///
/// A position after the last character of a line holds no character, and an
/// empty line holds none either. Both count as blank.
pub(super) fn is_blank_at(buffer: &TextBuffer, cursor: Cursor) -> TextRead<bool> {
    Ok(buffer
        .line_text(cursor.line())?
        .chars()
        .nth(cursor.column().get())
        .is_none_or(|character| CharClass::of(character) == CharClass::Blank))
}

/// Moves the cursor to the end of the next word.
pub(super) fn move_next_word_end(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
) -> TextRead<Cursor> {
    repeat_walk(buffer, cursor, limit, count, WordWalker::next_word_end)
}

fn move_to_line_keeping_column(
    buffer: &TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    line: usize,
) -> TextRead<Cursor> {
    let clamped = line.min(buffer.line_count() - 1);
    let index = buffer
        .line_index(clamped)
        .expect("the clamp keeps the line index inside the buffer");
    let column = cursor
        .preferred_column()
        .resolve(limit.last_column(buffer.line_len_chars(index)?));
    Cursor::clamped_with_preferred(buffer, clamped, column, cursor.preferred_column(), limit)
}

fn first_non_blank_column(buffer: &TextBuffer, line: LineIndex) -> TextRead<usize> {
    let text = buffer.line_text(line)?;
    // A line of blanks holds no non-blank character. Vim moves to its last
    // character, so the cursor stays inside the line.
    Ok(text
        .chars()
        .position(|character| !character.is_whitespace())
        .unwrap_or_else(|| text.chars().count().saturating_sub(1)))
}

fn last_non_blank_column(buffer: &TextBuffer, line: LineIndex) -> TextRead<usize> {
    // A line of blanks holds no non-blank character. Vim keeps `g_` in the
    // first column there, so the cursor stays inside the line.
    Ok(buffer
        .line_text(line)?
        .chars()
        .enumerate()
        .filter(|(_, character)| !character.is_whitespace())
        .map(|(column, _)| column)
        .last()
        .unwrap_or(0))
}

/// Repeats one word walk and stops as soon as the walk makes no progress.
///
/// The early stop bounds the work of a large count at the buffer limits.
fn repeat_walk<'a>(
    buffer: &'a TextBuffer,
    cursor: Cursor,
    limit: ColumnLimit,
    count: usize,
    step: fn(&mut WordWalker<'a>, WalkPosition) -> TextRead<WalkPosition>,
) -> TextRead<Cursor> {
    let mut walker = WordWalker::new(buffer);
    let mut position = walker.position_of(cursor)?;
    for _ in 0..count {
        let next = step(&mut walker, position)?;
        if next == position {
            break;
        }
        position = next;
    }
    let column = walker.column_of(position)?;
    Cursor::clamped(buffer, position.line, column, limit)
}

/// One position in the cluster stream of the buffer.
///
/// `cluster` counts the grapheme clusters of its line, so one step never enters
/// a cluster. The count of clusters names the line terminator. On the last line
/// that is the end of the buffer. The walker needs that extra slot, because a
/// word run must stop at a line break.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WalkPosition {
    line: usize,
    cluster: usize,
}

/// Where one step over a word start ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WalkStop {
    /// At the next word start, also on a later line.
    WordStart,
    /// At the next word start or at the first line end, whichever comes first.
    LineEnd,
}

/// A character reader for the word motions.
///
/// The reader keeps the characters of one line, because a word walk moves
/// through neighboring positions and reads the same line many times.
struct WordWalker<'a> {
    buffer: &'a TextBuffer,
    line_count: usize,
    cached_line: Option<usize>,
    cached_clusters: Vec<Cluster>,
    cached_len_chars: usize,
}

/// The source column and the class of one grapheme cluster.
struct Cluster {
    column: usize,
    class: CharClass,
}

impl<'a> WordWalker<'a> {
    fn new(buffer: &'a TextBuffer) -> Self {
        Self {
            buffer,
            line_count: buffer.line_count(),
            cached_line: None,
            cached_clusters: Vec::new(),
            cached_len_chars: 0,
        }
    }

    fn clusters(&mut self, line: usize) -> TextRead<&[Cluster]> {
        if self.cached_line != Some(line) {
            let index = self
                .buffer
                .line_index(line)
                .expect("the walker never leaves the buffer lines");
            let text = self.buffer.line_text(index)?;
            let mut column = 0;
            self.cached_clusters = grapheme::clusters(&text)
                .map(|cluster| {
                    let start = column;
                    column += cluster.chars().count();
                    Cluster {
                        column: start,
                        class: cluster
                            .chars()
                            .next()
                            .map_or(CharClass::Blank, CharClass::of),
                    }
                })
                .collect();
            self.cached_len_chars = column;
            self.cached_line = Some(line);
        }
        Ok(&self.cached_clusters)
    }

    /// Returns the walk position of one cursor, which stands on a boundary.
    fn position_of(&mut self, cursor: Cursor) -> TextRead<WalkPosition> {
        let line = cursor.line().get();
        let column = cursor.column().get();
        let cluster = self
            .clusters(line)?
            .partition_point(|cluster| cluster.column < column);
        Ok(WalkPosition { line, cluster })
    }

    /// Returns the source column of one walk position.
    fn column_of(&mut self, position: WalkPosition) -> TextRead<usize> {
        let column = self
            .clusters(position.line)?
            .get(position.cluster)
            .map(|cluster| cluster.column);
        Ok(column.unwrap_or(self.cached_len_chars))
    }

    fn line_len(&mut self, line: usize) -> TextRead<usize> {
        Ok(self.clusters(line)?.len())
    }

    fn class_at(&mut self, position: WalkPosition) -> TextRead<CharClass> {
        Ok(self
            .clusters(position.line)?
            .get(position.cluster)
            .map_or(CharClass::Blank, |cluster| cluster.class))
    }

    /// Reports whether the position is the only slot of an empty line.
    ///
    /// Vim treats an empty line as one word, so `w` and `b` stop on it.
    fn is_empty_line(&mut self, position: WalkPosition) -> TextRead<bool> {
        Ok(self.line_len(position.line)? == 0)
    }

    fn next(&mut self, position: WalkPosition) -> TextRead<Option<WalkPosition>> {
        if position.cluster < self.line_len(position.line)? {
            return Ok(Some(WalkPosition {
                line: position.line,
                cluster: position.cluster + 1,
            }));
        }
        if position.line + 1 < self.line_count {
            return Ok(Some(WalkPosition {
                line: position.line + 1,
                cluster: 0,
            }));
        }
        Ok(None)
    }

    fn previous(&mut self, position: WalkPosition) -> TextRead<Option<WalkPosition>> {
        if position.cluster > 0 {
            return Ok(Some(WalkPosition {
                line: position.line,
                cluster: position.cluster - 1,
            }));
        }
        if position.line > 0 {
            let line = position.line - 1;
            return Ok(Some(WalkPosition {
                line,
                cluster: self.line_len(line)?,
            }));
        }
        Ok(None)
    }

    fn next_word_start(&mut self, from: WalkPosition) -> TextRead<WalkPosition> {
        self.next_word_start_until(from, WalkStop::WordStart)
    }

    fn next_word_start_until(
        &mut self,
        from: WalkPosition,
        stop: WalkStop,
    ) -> TextRead<WalkPosition> {
        let start_class = self.class_at(from)?;
        let mut in_start_word = start_class != CharClass::Blank;
        let mut position = from;
        loop {
            let Some(next) = self.next(position)? else {
                return Ok(position);
            };
            position = next;
            // The first column is a new line, and the line length is its end.
            if stop == WalkStop::LineEnd
                && (position.cluster == 0 || position.cluster == self.line_len(position.line)?)
            {
                return Ok(position);
            }
            if in_start_word && self.class_at(position)? == start_class {
                continue;
            }
            in_start_word = false;
            if self.class_at(position)? != CharClass::Blank || self.is_empty_line(position)? {
                return Ok(position);
            }
        }
    }

    fn next_word_end(&mut self, from: WalkPosition) -> TextRead<WalkPosition> {
        let Some(mut position) = self.next(from)? else {
            return Ok(from);
        };
        // An empty line holds no character, so `e` passes over it.
        while self.class_at(position)? == CharClass::Blank {
            match self.next(position)? {
                Some(next) => position = next,
                None => return Ok(position),
            }
        }
        let class = self.class_at(position)?;
        while let Some(next) = self.next(position)? {
            if self.class_at(next)? != class {
                break;
            }
            position = next;
        }
        Ok(position)
    }

    fn previous_word_start(&mut self, from: WalkPosition) -> TextRead<WalkPosition> {
        let Some(mut position) = self.previous(from)? else {
            return Ok(from);
        };
        loop {
            if self.class_at(position)? != CharClass::Blank {
                break;
            }
            if self.is_empty_line(position)? {
                return Ok(position);
            }
            match self.previous(position)? {
                Some(previous) => position = previous,
                None => return Ok(position),
            }
        }
        let class = self.class_at(position)?;
        while let Some(previous) = self.previous(position)? {
            if self.class_at(previous)? != class {
                break;
            }
            position = previous;
        }
        Ok(position)
    }
}
