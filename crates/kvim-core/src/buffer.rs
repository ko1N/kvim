//! The transactional text buffer.
//!
//! The buffer owns the rope, the detected line ending, the buffer version, and
//! the bounded undo history. It performs no input and no output. A caller loads
//! the text elsewhere and hands the text to [`TextBuffer::from_text`].
//!
//! # Line ends
//!
//! This module owns the one definition of a line end. Only a line feed (LF) and
//! a carriage return with a line feed (CRLF) end a line. Every other character,
//! such as a lone carriage return, a form feed, or U+2028, is text inside its
//! line. Each line keeps its own ending. See `docs/text-model.md`.

use std::borrow::Cow;
use std::fmt;

use ropey::{Rope, RopeSlice};
use thiserror::Error;

use super::coordinates::{ByteOffset, CharPosition, CoordinateError, LineIndex, SourceColumn};
use super::history::{
    AppliedChange, AppliedTransaction, HistoryMove, HistoryState, Replaced, UndoHistory, UndoStepId,
};
use super::transaction::{CharRange, EditTransaction, TextChange, TransactionError};

/// The default and largest supported text-buffer size, in bytes.
///
/// Anchor: temporary until the large-file design (D-026, D-022).
pub const BUFFER_BYTES_MAX: u64 = 4 * 1024 * 1024;

/// The largest text that kvim copies out of a buffer, in bytes.
///
/// One register value and one clipboard transfer hold at most this much. It is
/// the text bound of a buffer and the two bytes of one CRLF line ending, so a
/// yank of a complete buffer always fits.
pub const COPIED_TEXT_BYTES_MAX: usize = BUFFER_BYTES_MAX as usize + 2;
// The text bound fits the address space of every supported target.
const _: () = assert!(BUFFER_BYTES_MAX < usize::MAX as u64 - 2);

/// A validated persistent limit for logical file-content bytes.
///
/// The limit includes the synthetic final line terminator that [`TextBuffer`]
/// keeps when [`FinalLineEnding::Absent`] records that the file had none.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BufferBytesMax(u64);

impl BufferBytesMax {
    /// Creates a buffer byte limit.
    ///
    /// # Errors
    ///
    /// Returns [`BufferBytesMaxError`] when `bytes` is zero or exceeds
    /// [`BUFFER_BYTES_MAX`].
    pub const fn new(bytes: u64) -> Result<Self, BufferBytesMaxError> {
        if bytes == 0 || bytes > BUFFER_BYTES_MAX {
            return Err(BufferBytesMaxError { bytes });
        }
        Ok(Self(bytes))
    }

    /// Returns the limit in bytes.
    #[must_use]
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Default for BufferBytesMax {
    fn default() -> Self {
        Self(BUFFER_BYTES_MAX)
    }
}

/// A rejected text-buffer byte limit.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("the buffer byte limit {bytes} must be between 1 and {BUFFER_BYTES_MAX}")]
pub struct BufferBytesMaxError {
    /// The rejected limit, in bytes.
    pub bytes: u64,
}

/// A rejected buffer load.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum LoadError {
    /// The text is larger than the configured maximum file size.
    #[error("the text holds {bytes} bytes; the limit is {max_bytes} bytes")]
    TooLarge {
        /// The size of the rejected text, in bytes.
        bytes: u64,
        /// The configured maximum size, in bytes.
        max_bytes: u64,
    },
}

/// A rejected edit transaction.
///
/// The buffer validates the complete transaction before the first change, so a
/// rejected transaction leaves the buffer unchanged.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum EditError {
    /// A change range falls outside the current buffer.
    #[error("the change range {start}..{end} is outside the buffer of {len_chars} characters")]
    RangeOutOfBounds {
        /// The start position of the rejected range.
        start: usize,
        /// The end position of the rejected range.
        end: usize,
        /// The buffer length, in characters.
        len_chars: usize,
    },
    /// The recorded cursor position falls outside the current buffer.
    #[error("the cursor position {position} is outside the buffer of {len_chars} characters")]
    CursorOutOfBounds {
        /// The rejected cursor position.
        position: usize,
        /// The buffer length, in characters.
        len_chars: usize,
    },
    /// The resulting buffer would not end in a line terminator.
    #[error("the edit would remove the final line terminator")]
    MissingFinalLineTerminator,
    /// The resulting buffer would exceed its persistent byte limit.
    #[error("the edit would produce {bytes} bytes; the limit is {max_bytes} bytes")]
    TooLarge {
        /// The size of the rejected result, in bytes.
        bytes: u64,
        /// The persistent buffer limit, in bytes.
        max_bytes: u64,
    },
}

/// The number of complete text replacements that one loaded buffer applied.
///
/// Edit versions restart at zero after replacement. The generation never
/// restarts while the loaded buffer keeps its identity.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BufferGeneration(u64);

impl BufferGeneration {
    /// Creates a generation from a persisted number.
    #[must_use]
    #[inline]
    pub const fn from_number(number: u64) -> Self {
        Self(number)
    }

    /// Returns the generation number.
    #[must_use]
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(
            self.0
                .checked_add(1)
                .expect("a u64 generation counts more replacements than one loaded buffer applies"),
        )
    }
}

/// The text identity within one loaded buffer.
///
/// A generation distinguishes complete replacements. A version distinguishes
/// edit transactions within that generation.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BufferRevision {
    generation: BufferGeneration,
    version: BufferVersion,
}

impl BufferRevision {
    /// Creates one text identity from its two dimensions.
    #[must_use]
    pub const fn new(generation: BufferGeneration, version: BufferVersion) -> Self {
        Self {
            generation,
            version,
        }
    }

    /// Returns the complete-replacement generation.
    #[must_use]
    pub const fn generation(self) -> BufferGeneration {
        self.generation
    }

    /// Returns the edit version within the generation.
    #[must_use]
    pub const fn version(self) -> BufferVersion {
        self.version
    }
}

impl From<BufferVersion> for BufferRevision {
    fn from(version: BufferVersion) -> Self {
        Self::new(BufferGeneration::default(), version)
    }
}

/// The number of state changes that one buffer applied.
///
/// Background analysis, formatting, and language-server results carry the
/// generation beside this version, so the editor rejects an obsolete result.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BufferVersion(u64);

impl BufferVersion {
    /// Creates a version from a persisted number.
    #[must_use]
    #[inline]
    pub const fn from_number(number: u64) -> Self {
        Self(number)
    }

    /// Returns the version number.
    #[must_use]
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(
            self.0
                .checked_add(1)
                .expect("a u64 version counts more edits than one session applies"),
        )
    }
}

/// The line terminator that the buffer keeps and writes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineEnding {
    /// One line feed. This is the default on macOS and Linux.
    #[default]
    Lf,
    /// One carriage return and one line feed.
    Crlf,
}

impl LineEnding {
    /// Detects the line ending of loaded text.
    ///
    /// The first line break decides. Text without a line break uses
    /// [`LineEnding::Lf`]. Text with mixed line breaks keeps its existing lines
    /// unchanged and uses the detected ending for new lines.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::LineEnding;
    ///
    /// assert_eq!(LineEnding::detect("one\r\ntwo\n"), LineEnding::Crlf);
    /// assert_eq!(LineEnding::detect("one\ntwo\r\n"), LineEnding::Lf);
    /// assert_eq!(LineEnding::detect("one line"), LineEnding::Lf);
    /// ```
    #[must_use]
    pub fn detect(text: &str) -> Self {
        match text.find('\n') {
            Some(index) if text[..index].ends_with('\r') => Self::Crlf,
            _ => Self::Lf,
        }
    }

    /// Returns the characters that terminate one line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    /// Ends each line of new text with this line ending.
    ///
    /// A line feed that already follows a carriage return stays as it is, and a
    /// lone carriage return is text. [`LineEnding::Lf`] changes nothing, so a
    /// CRLF line of the new text keeps its ending.
    ///
    /// Use this only for text that is new to the buffer. Text that moves inside
    /// one buffer keeps the ending of each line.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::LineEnding;
    ///
    /// assert_eq!(LineEnding::Crlf.ending_lines("a\nb\r\nc"), "a\r\nb\r\nc");
    /// assert_eq!(LineEnding::Lf.ending_lines("a\r\n"), "a\r\n");
    /// ```
    #[must_use]
    pub fn ending_lines(self, text: &str) -> Cow<'_, str> {
        if self == Self::Lf || !text.contains('\n') {
            return Cow::Borrowed(text);
        }
        Cow::Owned(Self::with_line_feeds(text).replace('\n', self.as_str()))
    }

    /// Ends each line of one text with a line feed alone.
    ///
    /// This is the form that a text holds outside a buffer, such as a register
    /// value.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::LineEnding;
    ///
    /// assert_eq!(LineEnding::with_line_feeds("a\r\nb\rc\n"), "a\nb\rc\n");
    /// ```
    #[must_use]
    pub fn with_line_feeds(text: &str) -> Cow<'_, str> {
        if text.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(text)
        }
    }
}

/// Whether the buffer holds a line, as the reference editor counts it.
///
/// The rope always ends with a line ending, so its text alone cannot tell an
/// empty buffer from a buffer with one empty line. A save writes no byte for the
/// first and one line ending for the second.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BufferLines {
    /// A new or empty file, or a linewise delete of every line.
    NoLine,
    /// At least one line, which can be empty.
    Held,
}

/// Bounded mutable text with validated coordinates and undoable transactions.
///
/// # Examples
///
/// ```
/// use kvim_core::{BufferBytesMax, EditTransaction, TextBuffer, TextChange};
///
/// let mut buffer = TextBuffer::from_text("fn main() {}\n", BufferBytesMax::default())
///     .expect("the text is small");
/// assert!(!buffer.is_modified());
///
/// let cursor = buffer.char_position(0).expect("the position exists");
/// buffer
///     .apply(EditTransaction::single(cursor, TextChange::insert(cursor, "// note\n")))
///     .expect("the position fits the buffer");
/// assert_eq!(buffer.line_count(), 2);
/// assert!(buffer.is_modified());
///
/// assert_eq!(buffer.undo(), Some(cursor));
/// assert_eq!(buffer.to_string(), "fn main() {}\n");
/// assert!(!buffer.is_modified());
/// ```
#[derive(Clone, Debug)]
pub struct TextBuffer {
    /// The buffer text. It always ends with a line ending, so every line of the
    /// buffer, including the last one, carries its own terminator.
    rope: Rope,
    line_ending: LineEnding,
    /// The ending that the load added to the last line, which the loaded text
    /// held without one.
    added_line_ending: Option<LineEnding>,
    lines: BufferLines,
    /// The position of each carriage return that no line feed follows, in
    /// ascending order. The load reads the complete text for it one time. Each
    /// later change updates it from the changed ranges alone.
    lone_carriage_returns: Vec<CharPosition>,
    bytes_max: BufferBytesMax,
    generation: BufferGeneration,
    version: BufferVersion,
    history: UndoHistory,
    /// The lines that the last transaction, undo, or redo removed and inserted.
    /// It holds one entry for each change, so the buffer bound covers it.
    line_splices: Vec<LineSplice>,
    /// The ranges that the last transaction, undo, or redo replaced, with the
    /// same bound.
    text_splices: Vec<TextSplice>,
}

/// One range of the previous text and the range that replaced it.
///
/// The splices of one change ascend. `removed` names the text before the
/// change, and `inserted` names the text after the complete change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextSplice {
    /// The replaced range of the previous text.
    pub removed: CharRange,
    /// The range of the present text that replaced it.
    pub inserted: CharRange,
}

/// Returns the splices of one history step, or of its reversal.
fn text_splices(entry: &AppliedTransaction, reversed: bool) -> Vec<TextSplice> {
    let range = |start: usize, chars: usize| {
        CharRange::new(
            CharPosition::from_validated(start),
            CharPosition::from_validated(start + chars),
        )
        .expect("a range of a start and a length ascends")
    };
    entry
        .changes
        .iter()
        .map(|change| {
            let old = range(change.start, change.removed_chars);
            let new = range(change.new_start, change.inserted_chars);
            let (removed, inserted) = if reversed { (new, old) } else { (old, new) };
            TextSplice { removed, inserted }
        })
        .collect()
}

/// The whole lines that one change removed and inserted.
///
/// A caller applies the splices of one transaction in order to a line index of
/// the old text. Each splice names lines as the earlier splices left them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineSplice {
    /// The first removed line, and the line in front of which the new lines go.
    pub first: usize,
    /// The number of removed lines.
    pub removed: usize,
    /// The number of inserted lines.
    pub inserted: usize,
}

impl TextBuffer {
    /// Creates a buffer from text that a caller already holds in memory.
    ///
    /// The buffer detects the line ending of the text and uses it for new
    /// lines. It ends the last line with that ending when the text did not, so
    /// the buffer text always ends with a line ending, and a save writes it.
    /// Empty text loads as a buffer that holds no line.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::TooLarge`] when the text that a save writes exceeds
    /// `bytes_max`. That includes an added last line ending.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, LoadError, TextBuffer};
    ///
    /// let bytes_max = BufferBytesMax::new(5).expect("the limit is valid");
    /// let buffer = TextBuffer::from_text("four", bytes_max).expect("five bytes fit");
    /// assert_eq!(buffer.file_content(), "four\n");
    /// assert_eq!(
    ///     TextBuffer::from_text("hello", bytes_max).unwrap_err(),
    ///     LoadError::TooLarge { bytes: 6, max_bytes: 5 },
    /// );
    /// ```
    pub fn from_text(text: &str, bytes_max: BufferBytesMax) -> Result<Self, LoadError> {
        assert_rope_line_ends();
        let line_ending = LineEnding::detect(text);
        let lines = if text.is_empty() {
            BufferLines::NoLine
        } else {
            BufferLines::Held
        };
        let added_line_ending =
            (lines == BufferLines::Held && !text.ends_with('\n')).then_some(line_ending);
        let added_bytes = added_line_ending.map_or(0, |ending| ending.as_str().len());
        let bytes = text.len().saturating_add(added_bytes) as u64;
        if bytes > bytes_max.get() {
            return Err(LoadError::TooLarge {
                bytes,
                max_bytes: bytes_max.get(),
            });
        }

        let mut rope = Rope::from_str(text);
        if !text.ends_with('\n') {
            rope.insert(rope.len_chars(), line_ending.as_str());
        }
        let lone_carriage_returns = lone_carriage_returns_of(&rope);
        Ok(Self {
            rope,
            line_ending,
            added_line_ending,
            lines,
            lone_carriage_returns,
            bytes_max,
            generation: BufferGeneration::default(),
            version: BufferVersion(0),
            history: UndoHistory::new(),
            line_splices: Vec::new(),
            text_splices: Vec::new(),
        })
    }

    /// Returns the text that a save writes.
    ///
    /// Each line carries its own ending, and the last line always carries one.
    /// A buffer that holds no line writes no byte.
    #[must_use]
    pub fn file_content(&self) -> String {
        match self.lines {
            BufferLines::NoLine => String::new(),
            BufferLines::Held => self.to_string(),
        }
    }

    /// Returns the line ending that the load added to the last line.
    ///
    /// A caller that needs the bytes of the loaded file removes this ending
    /// from the [`TextBuffer::file_content`] of the unchanged buffer.
    #[must_use]
    pub const fn added_line_ending(&self) -> Option<LineEnding> {
        self.added_line_ending
    }

    /// Takes the load state of the buffer that holds the file of this text.
    ///
    /// A restored undo history rebuilds the text from an older state, so it
    /// cannot know what the file holds. Call this only when both buffers hold
    /// the same text.
    pub fn adopt_load_state(&mut self, file: &Self) {
        debug_assert_eq!(self.rope, file.rope, "the caller compared both texts");
        self.added_line_ending = file.added_line_ending;
        self.lines = file.lines;
    }

    /// Returns the persistent logical file-content byte limit of this buffer.
    #[must_use]
    pub const fn bytes_max(&self) -> BufferBytesMax {
        self.bytes_max
    }

    /// Returns the internal buffer length, in bytes.
    ///
    /// A buffer that holds no line still keeps one line ending here. Use
    /// [`TextBuffer::logical_len_bytes`] for the bounded file-content measure.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Returns the length of [`TextBuffer::file_content`], in bytes.
    #[must_use]
    pub fn logical_len_bytes(&self) -> usize {
        match self.lines {
            BufferLines::NoLine => 0,
            BufferLines::Held => self.rope.len_bytes(),
        }
    }

    /// Returns the buffer length, in characters.
    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Returns the number of lines.
    ///
    /// A line ending terminates its line, so it opens no further empty line.
    /// `"one\ntwo\n"` holds two lines, exactly as the reference editor counts
    /// them, and so does `"one\ntwo"`. Empty text holds one empty line, so every
    /// buffer holds line zero.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, TextBuffer};
    ///
    /// let limit = BufferBytesMax::default();
    /// assert_eq!(TextBuffer::from_text("one\ntwo\n", limit).unwrap().line_count(), 2);
    /// assert_eq!(TextBuffer::from_text("one\ntwo", limit).unwrap().line_count(), 2);
    /// assert_eq!(TextBuffer::from_text("", limit).unwrap().line_count(), 1);
    /// ```
    #[must_use]
    pub fn line_count(&self) -> usize {
        // The terminator of the last line is the end of the text, so the rope
        // counts the empty text behind it as one more line.
        self.rope.len_lines() - 1
    }

    /// Returns the line ending that the buffer gives a new line.
    #[must_use]
    pub const fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Returns the complete text identity of this loaded buffer state.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        BufferRevision::new(self.generation, self.version)
    }

    /// Replaces this text and advances its complete-replacement generation.
    ///
    /// `replacement` must be a newly loaded buffer at generation zero. It can
    /// carry restored undo history and its resulting edit version. This method
    /// derives the next generation from `self`, resets the replacement version
    /// to zero, and preserves its history. Callers cannot supply a generation
    /// from another buffer. The replacement must use the same validated byte
    /// limit.
    pub fn advance_replacement(&mut self, mut replacement: Self) {
        assert_eq!(
            replacement.bytes_max, self.bytes_max,
            "a replacement must preserve the persistent byte limit"
        );
        assert_eq!(
            replacement.generation,
            BufferGeneration::default(),
            "a replacement must be newly loaded and must not carry another buffer generation"
        );
        replacement.generation = self.generation.next();
        replacement.version = BufferVersion::default();
        // No change relates the replacement to the text that it replaces.
        replacement.text_splices = Vec::new();
        *self = replacement;
    }

    /// Returns the number of state changes that the buffer applied.
    #[must_use]
    pub const fn version(&self) -> BufferVersion {
        self.version
    }

    /// Returns a read-only copy of the text of the current version.
    ///
    /// The copy shares the rope storage, so it costs no text memory, and it
    /// holds no undo history. A caller keeps it to convert positions of the
    /// version that an edit transaction replaced.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, EditTransaction, TextBuffer, TextChange};
    ///
    /// let mut buffer = TextBuffer::from_text("alpha\n", BufferBytesMax::default())
    ///     .expect("the text is small");
    /// let before = buffer.snapshot();
    ///
    /// let cursor = buffer.char_position(0).expect("the position exists");
    /// buffer
    ///     .apply(EditTransaction::single(cursor, TextChange::insert(cursor, "// ")))
    ///     .expect("the position fits the buffer");
    ///
    /// assert_eq!(before.to_string(), "alpha\n");
    /// assert_ne!(before.revision(), buffer.revision());
    /// ```
    #[must_use]
    pub fn snapshot(&self) -> Self {
        Self {
            rope: self.rope.clone(),
            line_ending: self.line_ending,
            added_line_ending: self.added_line_ending,
            lines: self.lines,
            lone_carriage_returns: self.lone_carriage_returns.clone(),
            bytes_max: self.bytes_max,
            generation: self.generation,
            version: self.version,
            history: UndoHistory::new(),
            line_splices: Vec::new(),
            text_splices: Vec::new(),
        }
    }

    /// Reports whether the buffer differs from the last saved state.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.history.is_modified()
    }

    /// Records the current state as the saved state.
    pub fn mark_saved(&mut self) {
        self.history.mark_saved();
    }

    /// Validates a byte offset against the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::ByteOutOfBounds`] beyond the buffer and
    /// [`CoordinateError::ByteSplitsCharacter`] inside a character.
    pub fn byte_offset(&self, offset: usize) -> Result<ByteOffset, CoordinateError> {
        let len_bytes = self.rope.len_bytes();
        if offset > len_bytes {
            return Err(CoordinateError::ByteOutOfBounds { offset, len_bytes });
        }
        // The rope rounds a byte inside a character down to that character, so
        // the round trip proves the boundary.
        if self.rope.char_to_byte(self.rope.byte_to_char(offset)) != offset {
            return Err(CoordinateError::ByteSplitsCharacter { offset });
        }
        Ok(ByteOffset::from_validated(offset))
    }

    /// Validates a character position against the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::CharOutOfBounds`] beyond the buffer.
    pub fn char_position(&self, position: usize) -> Result<CharPosition, CoordinateError> {
        let len_chars = self.rope.len_chars();
        if position > len_chars {
            return Err(CoordinateError::CharOutOfBounds {
                position,
                len_chars,
            });
        }
        Ok(CharPosition::from_validated(position))
    }

    /// Validates a line index against the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::LineOutOfBounds`] for a line that the buffer
    /// does not hold.
    pub fn line_index(&self, index: usize) -> Result<LineIndex, CoordinateError> {
        let line_count = self.line_count();
        if index >= line_count {
            return Err(CoordinateError::LineOutOfBounds { index, line_count });
        }
        Ok(LineIndex::from_validated(index))
    }

    /// Validates a source column against one line.
    ///
    /// The column at the line length is the position after the last character.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::ColumnOutOfBounds`] beyond the line content.
    pub fn source_column(
        &self,
        line: LineIndex,
        column: usize,
    ) -> Result<SourceColumn, CoordinateError> {
        let line_len_chars = self.line_len_chars(line);
        if column > line_len_chars {
            return Err(CoordinateError::ColumnOutOfBounds {
                column,
                line_len_chars,
            });
        }
        Ok(SourceColumn::from_validated(column))
    }

    /// Converts a byte offset into a character position.
    #[must_use]
    pub fn byte_to_char(&self, offset: ByteOffset) -> CharPosition {
        CharPosition::from_validated(self.rope.byte_to_char(offset.get()))
    }

    /// Converts a character position into a byte offset.
    #[must_use]
    pub fn char_to_byte(&self, position: CharPosition) -> ByteOffset {
        ByteOffset::from_validated(self.rope.char_to_byte(position.get()))
    }

    /// Returns the line that holds a character position.
    ///
    /// The position after the terminator of the last line lies behind every
    /// line, so it reports the index after the last line. That index is the
    /// end-of-text position that the language-server protocol expects, and it
    /// is not a line that [`TextBuffer::line_index`] accepts. Every caller that
    /// places a cursor clamps the line against [`TextBuffer::line_count`].
    #[must_use]
    pub fn char_to_line(&self, position: CharPosition) -> LineIndex {
        LineIndex::from_validated(self.rope.char_to_line(position.get()))
    }

    /// Returns the first character position of a line.
    #[must_use]
    pub fn line_start(&self, line: LineIndex) -> CharPosition {
        CharPosition::from_validated(self.rope.line_to_char(line.get()))
    }

    /// Returns the source column of a character position inside its line.
    ///
    /// A position on a line terminator reports the column after the last
    /// character of the line.
    #[must_use]
    pub fn char_to_column(&self, position: CharPosition) -> SourceColumn {
        let line = self.char_to_line(position);
        let start = self.line_start(line).get();
        let column = position.get() - start;
        SourceColumn::from_validated(column.min(self.line_len_chars(line)))
    }

    /// Converts a line and a source column into a character position.
    #[must_use]
    pub fn column_to_char(&self, line: LineIndex, column: SourceColumn) -> CharPosition {
        CharPosition::from_validated(self.line_start(line).get() + column.get())
    }

    /// Returns the text of one line without its terminator.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, TextBuffer};
    ///
    /// let buffer = TextBuffer::from_text("one\r\ntwo\r\n", BufferBytesMax::default())
    ///     .expect("the text is small");
    /// let line = buffer.line_index(0).expect("the first line exists");
    /// assert_eq!(buffer.line_text(line), "one");
    /// ```
    #[must_use]
    pub fn line_text(&self, line: LineIndex) -> String {
        self.line_slice(line).into()
    }

    /// Returns the number of characters in one line, without its terminator.
    #[must_use]
    pub fn line_len_chars(&self, line: LineIndex) -> usize {
        self.line_slice(line).len_chars()
    }

    /// Reports whether one line holds ASCII characters only.
    ///
    /// A caller that segments the line into grapheme clusters uses this as a
    /// fast path, because every ASCII character is its own cluster. The check
    /// reads the stored chunks and allocates nothing, unlike
    /// [`TextBuffer::line_text`]. `core` holds no segmentation table, so the
    /// segmentation itself belongs to the caller. See `docs/text-model.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, TextBuffer};
    ///
    /// let buffer = TextBuffer::from_text("one\ntw\u{f6}\n", BufferBytesMax::default())
    ///     .expect("the text is small");
    /// let first = buffer.line_index(0).expect("the first line exists");
    /// let second = buffer.line_index(1).expect("the second line exists");
    /// assert!(buffer.line_is_ascii(first));
    /// assert!(!buffer.line_is_ascii(second));
    /// ```
    #[must_use]
    pub fn line_is_ascii(&self, line: LineIndex) -> bool {
        self.line_slice(line).chunks().all(str::is_ascii)
    }

    /// Returns the text of one character range, with each line ending in it.
    ///
    /// The range must come from this text state.
    #[must_use]
    pub fn range_text(&self, range: CharRange) -> String {
        self.rope
            .slice(range.start().get()..range.end().get())
            .into()
    }

    /// Returns the position of each carriage return without a line feed.
    ///
    /// Such a character is text for the buffer. A protocol that counts it as a
    /// line end converts its lines with these positions.
    #[must_use]
    pub fn lone_carriage_returns(&self) -> &[CharPosition] {
        &self.lone_carriage_returns
    }

    /// Applies one transaction as one state change and records it for undo.
    ///
    /// # Errors
    ///
    /// Returns [`EditError`] when a range or the recorded cursor falls outside
    /// the current buffer, when the result has no final line terminator, or
    /// when the result exceeds the persistent byte limit. The buffer stays
    /// unchanged in each case.
    pub fn apply(&mut self, transaction: EditTransaction) -> Result<BufferVersion, EditError> {
        let entry = self.apply_text(transaction)?;
        self.history.push(entry);
        Ok(self.version)
    }

    /// Applies one transaction to an undo step that can take further changes.
    ///
    /// The change joins the step that `open` names while that step is still the
    /// newest one. Otherwise it starts a new step. One undo and one redo cover
    /// the complete step, and both put the cursor at the position of its first
    /// transaction. The buffer changes at once, exactly as with
    /// [`TextBuffer::apply`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`TextBuffer::apply`], and then changes nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{BufferBytesMax, EditTransaction, TextBuffer, TextChange};
    ///
    /// let mut buffer = TextBuffer::from_text("\n", BufferBytesMax::default())
    ///     .expect("the text is small");
    /// let mut step = None;
    /// for (at, text) in [(0, "a"), (1, "b")] {
    ///     let at = buffer.char_position(at).expect("the position exists");
    ///     let typed = EditTransaction::single(at, TextChange::insert(at, text));
    ///     step = Some(buffer.apply_step(typed, step).expect("the text fits"));
    /// }
    ///
    /// buffer.undo();
    /// assert_eq!(buffer.to_string(), "\n");
    /// ```
    pub fn apply_step(
        &mut self,
        transaction: EditTransaction,
        open: Option<UndoStepId>,
    ) -> Result<UndoStepId, EditError> {
        let generation = self.generation;
        let open = open.filter(|id| id.generation == generation && self.history.is_open(id.serial));
        let mut entry = self.apply_text(transaction)?;
        let serial = match open {
            Some(id) => {
                self.history.join(entry);
                id.serial
            }
            None => {
                let serial = self.history.next_serial();
                entry.serial = Some(serial);
                entry.cursor_after = entry.cursor_before;
                self.history.push(entry);
                serial
            }
        };
        Ok(UndoStepId { generation, serial })
    }

    /// Returns every change of the applied history as one transaction.
    ///
    /// Returns `None` while the history holds no applied step. The transaction
    /// applies to the text below the oldest applied step. A caller runs a
    /// compound command on a [`TextBuffer::snapshot`], which starts with an
    /// empty history, and then applies the result to the live buffer as one
    /// state change.
    ///
    /// # Errors
    ///
    /// Returns a [`TransactionError`] when the combined change is not a valid
    /// transaction. The number of its parts has no limit.
    pub fn applied_transaction(&self) -> Result<Option<EditTransaction>, TransactionError> {
        let Some(entry) = self.history.combined() else {
            return Ok(None);
        };
        let mut changes = Vec::with_capacity(entry.changes.len());
        for change in entry.changes {
            let range = CharRange::new(
                CharPosition::from_validated(change.start),
                CharPosition::from_validated(change.start + change.removed_chars),
            )?;
            changes.push(TextChange::replace(range, change.inserted));
        }
        let transaction = EditTransaction::new(entry.cursor_before, changes)?;
        Ok(Some(match entry.lines_after {
            BufferLines::NoLine => transaction.without_lines(),
            BufferLines::Held => transaction,
        }))
    }

    /// Stages and publishes the text of one transaction, without its history.
    fn apply_text(
        &mut self,
        transaction: EditTransaction,
    ) -> Result<AppliedTransaction, EditError> {
        let len_chars = self.rope.len_chars();
        let cursor_before = transaction.cursor_before();
        if cursor_before.get() > len_chars {
            return Err(EditError::CursorOutOfBounds {
                position: cursor_before.get(),
                len_chars,
            });
        }
        // Stage the complete history entry and resulting rope. Validation must
        // finish before either live text or history changes.
        let mut changes = Vec::with_capacity(transaction.changes().len());
        let mut removed_total = 0;
        let mut inserted_total = 0;
        for change in transaction.changes() {
            let range = change.range();
            if range.end().get() > len_chars {
                return Err(EditError::RangeOutOfBounds {
                    start: range.start().get(),
                    end: range.end().get(),
                    len_chars,
                });
            }
            let start = range.start().get();
            let removed_chars = range.len_chars();
            let removed: String = self.rope.slice(start..start + removed_chars).into();
            let inserted = change.replacement().to_owned();
            let inserted_chars = inserted.chars().count();
            debug_assert!(
                start >= removed_total,
                "ascending non-overlapping ranges keep every start behind the removed text"
            );
            changes.push(AppliedChange {
                start,
                new_start: start + inserted_total - removed_total,
                removed,
                removed_chars,
                inserted,
                inserted_chars,
            });
            removed_total += removed_chars;
            inserted_total += inserted_chars;
        }

        let last = changes
            .last()
            .expect("a transaction holds at least one change");
        let cursor_after = CharPosition::from_validated(last.new_start + last.inserted_chars);
        let lines_after = if transaction.removes_every_line() {
            BufferLines::NoLine
        } else {
            BufferLines::Held
        };
        let entry = AppliedTransaction {
            changes,
            cursor_before,
            cursor_after,
            lines_before: self.lines,
            lines_after,
            serial: None,
            below: HistoryState::default(),
            above: HistoryState::default(),
        };
        let mut staged_rope = self.rope.clone();
        replay(&mut staged_rope, &entry);
        if !ends_with_line_ending(&staged_rope) {
            return Err(EditError::MissingFinalLineTerminator);
        }
        debug_assert!(
            lines_after == BufferLines::Held || staged_rope.len_lines() == 2,
            "a transaction that removes every line leaves one line ending"
        );
        let resulting_bytes = match lines_after {
            BufferLines::NoLine => 0,
            BufferLines::Held => staged_rope.len_bytes() as u64,
        };
        if resulting_bytes > self.bytes_max.get() {
            return Err(EditError::TooLarge {
                bytes: resulting_bytes,
                max_bytes: self.bytes_max.get(),
            });
        }

        self.line_splices = line_splices(
            &staged_rope,
            entry
                .changes
                .iter()
                .map(|change| (change.new_start, &*change.removed, &*change.inserted)),
        );
        self.text_splices = text_splices(&entry, false);
        self.rope = staged_rope;
        self.lines = lines_after;
        self.lone_carriage_returns = lone_carriage_returns_after(
            &self.lone_carriage_returns,
            &self.rope,
            entry.changes.iter().map(AppliedChange::forward),
        );
        self.version = self.version.next();
        Ok(entry)
    }

    /// Reverses the last applied transaction.
    ///
    /// Returns the cursor position that the buffer held before that
    /// transaction, or `None` when the history holds no further step.
    pub fn undo(&mut self) -> Option<CharPosition> {
        let Self {
            rope,
            lines,
            lone_carriage_returns,
            version,
            history,
            line_splices: splices,
            text_splices: replaced,
            ..
        } = self;
        let entry = history.step_back()?;
        *replaced = text_splices(entry, true);
        for change in entry.changes.iter().rev() {
            let start = change.new_start;
            rope.remove(start..start + change.inserted_chars);
            rope.insert(start, &change.removed);
        }
        *splices = line_splices(
            rope,
            entry
                .changes
                .iter()
                .map(|change| (change.start, &*change.inserted, &*change.removed)),
        );
        let cursor = entry.cursor_before;
        debug_assert!(
            ends_with_line_ending(rope),
            "undo restores a state with a final rope terminator"
        );
        *lines = entry.lines_before;
        *lone_carriage_returns = lone_carriage_returns_after(
            lone_carriage_returns,
            rope,
            entry.changes.iter().map(AppliedChange::backward),
        );
        *version = version.next();
        Some(cursor)
    }

    /// Reapplies the transaction above the current history position.
    ///
    /// Returns the cursor position after that transaction, or `None` when the
    /// history holds no further step.
    pub fn redo(&mut self) -> Option<CharPosition> {
        let Self {
            rope,
            lines,
            lone_carriage_returns,
            version,
            history,
            line_splices: splices,
            text_splices: replaced,
            ..
        } = self;
        let entry = history.step_forward()?;
        *replaced = text_splices(entry, false);
        replay(rope, entry);
        *splices = line_splices(
            rope,
            entry
                .changes
                .iter()
                .map(|change| (change.new_start, &*change.removed, &*change.inserted)),
        );
        debug_assert!(
            ends_with_line_ending(rope),
            "redo restores a state with a final rope terminator"
        );
        *lines = entry.lines_after;
        *lone_carriage_returns = lone_carriage_returns_after(
            lone_carriage_returns,
            rope,
            entry.changes.iter().map(AppliedChange::forward),
        );
        let cursor = entry.cursor_after;
        *version = version.next();
        Some(cursor)
    }

    /// Returns the lines that the last transaction, undo, or redo changed.
    ///
    /// A newly loaded text and a replacement text hold no splice, because no
    /// change relates their lines to the lines of the previous text.
    #[must_use]
    pub fn line_splices(&self) -> &[LineSplice] {
        &self.line_splices
    }

    /// Returns the ranges that the last transaction, undo, or redo replaced.
    ///
    /// A newly loaded text, a replacement text, and a snapshot hold none.
    #[must_use]
    pub fn text_splices(&self) -> &[TextSplice] {
        &self.text_splices
    }

    /// Returns the history states that the last transaction, undo, or redo
    /// led from and to.
    ///
    /// A newly loaded text and a snapshot made no move.
    #[must_use]
    pub const fn history_move(&self) -> Option<HistoryMove> {
        self.history.crossed()
    }

    fn line_slice(&self, line: LineIndex) -> RopeSlice<'_> {
        let slice = self.rope.line(line.get());
        let mut end = slice.len_chars();
        if end > 0 && slice.char(end - 1) == '\n' {
            end -= 1;
            if end > 0 && slice.char(end - 1) == '\r' {
                end -= 1;
            }
        }
        slice.slice(..end)
    }
}

impl fmt::Display for TextBuffer {
    /// Writes the complete buffer text, including every line terminator.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.rope.chunks() {
            formatter.write_str(chunk)?;
        }
        Ok(())
    }
}

/// Returns the line splices of changes that `rope` already holds.
///
/// Each change names its start in `rope`, the old text, and the new text. The
/// changes ascend.
fn line_splices<'a>(
    rope: &Rope,
    changes: impl Iterator<Item = (usize, &'a str, &'a str)>,
) -> Vec<LineSplice> {
    let breaks = |text: &str| RopeSlice::from(text).len_lines() - 1;
    let ends_a_line = |text: &str| text.is_empty() || text.ends_with('\n');
    changes
        .map(|(start, old, new)| {
            let line = rope.char_to_line(start);
            // A change of complete lines starts at its own line. Every other
            // change keeps the start of its first line, so it starts below it.
            let whole_lines =
                rope.line_to_char(line) == start && ends_a_line(old) && ends_a_line(new);
            LineSplice {
                first: line + usize::from(!whole_lines),
                removed: breaks(old),
                inserted: breaks(new),
            }
        })
        .filter(|splice| splice.removed > 0 || splice.inserted > 0)
        .collect()
}

/// Reports whether the text ends with a line ending.
fn ends_with_line_ending(rope: &Rope) -> bool {
    let len_chars = rope.len_chars();
    len_chars > 0 && rope.char(len_chars - 1) == '\n'
}

/// Asserts that the rope ends lines where this module does.
///
/// The `ropey` line features are global to one build. A dependent that enables
/// `cr_lines` or `unicode_lines` would make the rope count other line ends, so
/// every line number and every edit would be wrong.
fn assert_rope_line_ends() {
    assert_eq!(
        Rope::from_str("\r\u{b}\u{c}\u{85}\u{2028}\u{2029}").len_lines(),
        1,
        "kvim needs ropey without its `cr_lines` and `unicode_lines` features"
    );
}

/// Returns the position of each carriage return that no line feed follows.
///
/// The function reads the complete text, so only a load calls it.
fn lone_carriage_returns_of(rope: &Rope) -> Vec<CharPosition> {
    let mut found = Vec::new();
    let mut chunk_start = 0;
    // A CRLF file holds one carriage return on each line. Thus the scan reads
    // the next byte from the chunk, not with one rope lookup for each one.
    let mut chunks = rope.chunks().peekable();
    while let Some(chunk) = chunks.next() {
        for (index, _) in chunk.match_indices('\r') {
            let next = chunk.as_bytes().get(index + 1).or_else(|| {
                chunks
                    .peek()
                    .and_then(|following| following.as_bytes().first())
            });
            if next != Some(&b'\n') {
                let at = chunk_start + index;
                found.push(CharPosition::from_validated(rope.byte_to_char(at)));
            }
        }
        chunk_start += chunk.len();
    }
    found
}

/// Returns the lone carriage returns of the text after one set of changes.
///
/// `before` holds the positions in the text before the changes, and `rope`
/// holds the text after them. The changes ascend. The function reads only the
/// replacement of each change and the one character in front of it, because a
/// change can give that character a different successor. It never reads the
/// rest of the text, so the cost of one edit follows the size of the edit.
fn lone_carriage_returns_after(
    before: &[CharPosition],
    rope: &Rope,
    changes: impl Iterator<Item = Replaced>,
) -> Vec<CharPosition> {
    let mut after: Vec<CharPosition> = Vec::with_capacity(before.len());
    let mut kept = before.iter().map(|position| position.get()).peekable();
    // The distance between a position behind the last change and its position
    // in the text after the changes.
    let mut grown = 0_usize;
    let mut shrunk = 0_usize;
    for change in changes {
        // The character in front of the change keeps its position, but its
        // successor can differ, so the scan below decides it again.
        while let Some(position) = kept.next_if(|position| position + 1 < change.old_start) {
            after.push(CharPosition::from_validated(position + grown - shrunk));
        }
        while kept
            .next_if(|position| *position < change.old_start + change.old_chars)
            .is_some()
        {}
        let first = change.new_start.saturating_sub(1);
        let end = change.new_start + change.new_chars;
        let mut chars = rope.chars_at(first).peekable();
        for position in first..end {
            let Some(character) = chars.next() else {
                break;
            };
            let lone = character == '\r' && chars.peek() != Some(&'\n');
            // Two changes that touch share the character between them.
            if lone && after.last().is_none_or(|last| last.get() < position) {
                after.push(CharPosition::from_validated(position));
            }
        }
        grown = end;
        shrunk = change.old_start + change.old_chars;
    }
    after.extend(kept.map(|position| CharPosition::from_validated(position + grown - shrunk)));
    debug_assert!(
        after.windows(2).all(|pair| pair[0] < pair[1]),
        "the kept positions and the scanned ranges both ascend"
    );
    after
}

/// Applies one recorded transaction to the rope.
///
/// The changes run in descending order, so the position of every remaining
/// change stays valid while the rope changes.
fn replay(rope: &mut Rope, entry: &AppliedTransaction) {
    for change in entry.changes.iter().rev() {
        rope.remove(change.start..change.start + change.removed_chars);
        rope.insert(change.start, &change.inserted);
    }
}
