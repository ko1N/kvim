//! The paged storage of a large file.
//!
//! [`PagedText`] holds a persistent tree of pieces over the file and over the
//! texts that the user added. It reads page text through a [`PageSource`], so
//! it does no input and no output. Each read returns a [`TextRead`]: a read of
//! a page that the source does not hold returns [`NotResident`], and the owner
//! repeats it on a worker over a snapshot with a source that waits.
//! `docs/large-files.md` owns the design.
//!
//! # The loaded part
//!
//! The text is the edited part and then the tail: the bytes of the file behind
//! the last edit, up to the end of the page index. The tail grows with the
//! index, so no position moves while the load runs, and an older undo state
//! also sees the growth. When the load ends, a file without a final line ending
//! gets one behind the tail.

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use thiserror::Error;

use super::buffer::{BufferGeneration, BufferRevision, BufferVersion, EditError, LineEnding};
use super::coordinates::{ByteOffset, CharPosition, CoordinateError, LineIndex, SourceColumn};
use super::history::UNDO_HISTORY_ENTRIES_MAX;
use super::page_index::{FileOffset, PageIndex, PageIndexError, PageNumber, PageSummary};
use super::piece::{PageSource, Pages, Piece, Sums};
use super::piece_tree::{self, Tree};
use super::residency::{NotResident, TextRead};
use super::transaction::{CharRange, EditTransaction};

/// A rejected edit of a large buffer. The buffer is unchanged.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum PagedEditError {
    /// The transaction does not fit the text.
    #[error(transparent)]
    Edit(#[from] EditError),
    /// The edit touches the end of the loaded part while the load runs.
    ///
    /// The next page continues the text there. The owner waits for the load.
    #[error("the edit touches the end of the loaded part of the file")]
    LoadingEnd,
}

/// One run of the text of a large buffer, in the order of a save.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PieceSpan {
    /// A byte range of the file.
    File(Range<FileOffset>),
    /// A byte range of a text that the user added.
    Added {
        /// The added text.
        text: Arc<str>,
        /// The range of `text`.
        range: Range<usize>,
    },
}

/// One text state: the edited part and the start of the tail.
#[derive(Clone, Debug)]
struct State {
    body: Tree,
    /// The file offset at which the tail starts.
    tail_start: u64,
    /// The characters and the line breaks of the file in front of the tail.
    tail_chars_before: u64,
    tail_breaks_before: u64,
    /// Whether the byte in front of the tail is a line feed.
    break_before_tail: bool,
    /// Whether the tail still follows the file. An edit behind the complete
    /// load moves the tail into the body and closes it.
    open: bool,
}

#[derive(Clone, Debug)]
struct Step {
    before: State,
    after: State,
    cursor_before: CharPosition,
    cursor_after: CharPosition,
}

#[derive(Clone, Copy)]
enum Measure {
    Bytes,
    Chars,
    Breaks,
}

impl Measure {
    const fn of(self, sums: Sums) -> u64 {
        match self {
            Self::Bytes => sums.bytes,
            Self::Chars => sums.chars,
            Self::Breaks => sums.breaks,
        }
    }
}

/// The text of a large file: pieces over the pages of the file.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use kvim_core::{EditTransaction, LineEnding, MemoryPages, PagedText, TextChange};
///
/// let pages = MemoryPages::new(b"one\ntwo\n");
/// let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
/// text.finish_load();
///
/// let at = text.char_position(4).expect("the position exists");
/// text.apply(&EditTransaction::single(at, TextChange::insert(at, "1.5\n")))
///     .expect("the pages are resident")
///     .expect("the position fits the text");
/// assert_eq!(text.text().as_deref(), Ok("one\n1.5\ntwo\n"));
/// assert_eq!(text.line_count(), 3);
///
/// // An undo step is one pointer to the older tree.
/// assert_eq!(text.undo(), Some(at));
/// assert_eq!(text.text().as_deref(), Ok("one\ntwo\n"));
/// ```
#[derive(Clone)]
pub struct PagedText {
    index: PageIndex,
    source: Arc<dyn PageSource>,
    state: State,
    /// Whether the index still grows.
    loading: bool,
    line_ending: LineEnding,
    /// The line ending that a file without a final one gets behind the tail.
    ending: Piece,
    generation: BufferGeneration,
    version: u64,
    /// The undo steps, oldest first. The steps in front of `applied` are
    /// applied. The bound is [`UNDO_HISTORY_ENTRIES_MAX`].
    history: VecDeque<Step>,
    applied: usize,
    /// The number of applied steps at the saved state, while it is reachable.
    saved: Option<usize>,
}

impl fmt::Debug for PagedText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PagedText")
            .field("len_bytes", &self.len_bytes())
            .field("pages", &self.index.page_count())
            .field("loading", &self.loading)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl PagedText {
    /// Creates the text over the pages that the index holds so far.
    ///
    /// The load runs until [`PagedText::finish_load`]. `line_ending` is the
    /// ending of the first line of the file, which a new line gets.
    #[must_use]
    pub fn new(index: PageIndex, source: Arc<dyn PageSource>, line_ending: LineEnding) -> Self {
        let ending = Piece::added(line_ending.as_str())
            .pop()
            .expect("a line ending is one piece");
        Self {
            index,
            source,
            state: State {
                body: None,
                tail_start: 0,
                tail_chars_before: 0,
                tail_breaks_before: 0,
                break_before_tail: false,
                open: true,
            },
            loading: true,
            line_ending,
            ending,
            generation: BufferGeneration::default(),
            version: 0,
            history: VecDeque::new(),
            applied: 0,
            saved: Some(0),
        }
    }

    /// Appends pages to the index, so the text grows at its end.
    ///
    /// No existing position moves. The load runs again after it, which is the
    /// state of a file that grew after its load.
    ///
    /// # Errors
    ///
    /// Returns the error of [`PageIndex::extend`], and then changes nothing.
    pub fn extend_index(
        &mut self,
        first: PageNumber,
        summaries: impl IntoIterator<Item = PageSummary>,
    ) -> Result<(), PageIndexError> {
        self.index.extend(first, summaries)?;
        self.loading = true;
        self.version += 1;
        Ok(())
    }

    /// Ends the load. A file without a final line ending gets one.
    pub fn finish_load(&mut self) {
        if self.loading {
            self.loading = false;
            self.version += 1;
        }
    }

    /// Reports whether the index still grows.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        self.loading
    }

    /// Returns the page index.
    #[must_use]
    pub const fn index(&self) -> &PageIndex {
        &self.index
    }

    /// Returns a read-only copy of the present text with another page source.
    ///
    /// The copy shares the tree and the index and holds no undo history. A
    /// worker reads far text through it with a source that waits for each page.
    #[must_use]
    pub fn snapshot(&self, source: Arc<dyn PageSource>) -> Self {
        Self {
            index: self.index.clone(),
            source,
            state: self.state.clone(),
            loading: self.loading,
            line_ending: self.line_ending,
            ending: self.ending.clone(),
            generation: self.generation,
            version: self.version,
            history: VecDeque::new(),
            applied: 0,
            saved: None,
        }
    }

    /// Returns the text identity of this state.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        BufferRevision::new(self.generation, BufferVersion::from_number(self.version))
    }

    /// Returns the line ending that a new line gets.
    #[must_use]
    pub const fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Reports whether the text differs from the last saved state.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.saved != Some(self.applied)
    }

    /// Records the present state as the saved state.
    pub const fn mark_saved(&mut self) {
        self.saved = Some(self.applied);
    }

    fn pages(&self) -> Pages<'_> {
        Pages {
            index: &self.index,
            source: &*self.source,
        }
    }

    /// Returns the pieces behind the body of `state`: the file part of the
    /// tail, and the line ending that the load added.
    fn tail(&self, state: &State) -> [Option<Piece>; 2] {
        if !state.open {
            return [None, None];
        }
        let sums = Sums {
            bytes: self.index.text_end().get() - state.tail_start,
            chars: self.index.chars() - state.tail_chars_before,
            breaks: self.index.line_breaks() - state.tail_breaks_before,
        };
        let file = (sums.bytes > 0).then_some(Piece::File {
            start: state.tail_start,
            sums,
            chars_before: state.tail_chars_before,
            breaks_before: state.tail_breaks_before,
        });
        let ending =
            (!self.loading && !self.index.ends_with_line_break()).then(|| self.ending.clone());
        [file, ending]
    }

    fn total(&self) -> Sums {
        self.tail(&self.state)
            .iter()
            .flatten()
            .fold(piece_tree::sums(&self.state.body), |total, piece| {
                total + piece.sums()
            })
    }

    /// Returns the sums of the text in front of one position. The position is
    /// a byte offset, a character, or the end of a line break counted from one.
    fn prefix(&self, measure: Measure, target: u64) -> TextRead<Option<Sums>> {
        let pages = self.pages();
        let body = &self.state.body;
        let mut before = piece_tree::sums(body);
        if target <= measure.of(before) {
            return match measure {
                Measure::Bytes => piece_tree::prefix_at_byte(body, pages, target),
                Measure::Chars => piece_tree::prefix_at_char(body, pages, target).map(Some),
                Measure::Breaks => piece_tree::prefix_at_break(body, pages, target).map(Some),
            };
        }
        for piece in self.tail(&self.state).iter().flatten() {
            let sums = piece.sums();
            if target <= measure.of(before) + measure.of(sums) {
                let inner = target - measure.of(before);
                let prefix = match measure {
                    Measure::Bytes => piece.prefix_at_byte(pages, inner)?,
                    Measure::Chars => Some(piece.prefix_at_char(pages, inner)?),
                    Measure::Breaks => Some(piece.prefix_at_break(pages, inner)?),
                };
                return Ok(prefix.map(|prefix| before + prefix));
            }
            before = before + sums;
        }
        Ok(Some(before))
    }

    fn prefix_at_char(&self, chars: usize) -> TextRead<Sums> {
        let prefix = self.prefix(Measure::Chars, chars as u64)?;
        Ok(prefix.expect("a character position splits no character"))
    }

    /// Returns the sums of the text in front of a line.
    fn prefix_at_line(&self, line: usize) -> TextRead<Sums> {
        if line == 0 {
            return Ok(Sums::default());
        }
        let prefix = self.prefix(Measure::Breaks, line as u64)?;
        Ok(prefix.expect("a line break splits no character"))
    }

    /// Returns the bytes of one byte range of the text.
    fn read(&self, range: Range<u64>) -> TextRead<Vec<u8>> {
        let pages = self.pages();
        let mut out = Vec::with_capacity((range.end - range.start) as usize);
        let mut before = piece_tree::sums(&self.state.body).bytes;
        piece_tree::read(
            &self.state.body,
            pages,
            range.start.min(before)..range.end.min(before),
            &mut out,
        )?;
        for piece in self.tail(&self.state).iter().flatten() {
            let len = piece.sums().bytes;
            let from = range.start.clamp(before, before + len) - before;
            let to = range.end.clamp(before, before + len) - before;
            if from < to {
                piece.read(pages, from..to, &mut out)?;
            }
            before += len;
        }
        Ok(out)
    }

    fn read_text(&self, range: Range<u64>) -> TextRead<String> {
        // Bytes that are no text are the bytes of another file state.
        String::from_utf8(self.read(range)?).map_err(|_| NotResident)
    }

    /// Reports whether the text of the present state ends with a line break.
    fn ends_with_break(&self) -> bool {
        if !self.loading {
            return true;
        }
        let state = &self.state;
        if state.open && self.index.text_end().get() > state.tail_start {
            self.index.ends_with_line_break()
        } else {
            state.break_before_tail
        }
    }

    /// Returns the text length, in bytes.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.total().bytes as usize
    }

    /// Returns the text length, in characters.
    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.total().chars as usize
    }

    /// Returns the number of lines.
    ///
    /// A line ending terminates its line. While the load runs, the text can end
    /// inside a line, and that line counts.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.total().breaks as usize + usize::from(!self.ends_with_break())
    }

    /// Validates a byte offset against the text.
    ///
    /// # Errors
    ///
    /// The read fails with [`NotResident`] when it needs a page that the
    /// source does not hold. The inner result is
    /// [`CoordinateError::ByteOutOfBounds`] beyond the text and
    /// [`CoordinateError::ByteSplitsCharacter`] inside a character.
    pub fn byte_offset(&self, offset: usize) -> TextRead<Result<ByteOffset, CoordinateError>> {
        let len_bytes = self.len_bytes();
        if offset > len_bytes {
            return Ok(Err(CoordinateError::ByteOutOfBounds { offset, len_bytes }));
        }
        Ok(match self.prefix(Measure::Bytes, offset as u64)? {
            Some(_) => Ok(ByteOffset::from_validated(offset)),
            None => Err(CoordinateError::ByteSplitsCharacter { offset }),
        })
    }

    /// Validates a character position against the text.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::CharOutOfBounds`] beyond the text.
    pub fn char_position(&self, position: usize) -> Result<CharPosition, CoordinateError> {
        let len_chars = self.len_chars();
        if position > len_chars {
            return Err(CoordinateError::CharOutOfBounds {
                position,
                len_chars,
            });
        }
        Ok(CharPosition::from_validated(position))
    }

    /// Validates a line index against the text.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::LineOutOfBounds`] for a line that the text
    /// does not hold.
    pub fn line_index(&self, index: usize) -> Result<LineIndex, CoordinateError> {
        let line_count = self.line_count();
        if index >= line_count {
            return Err(CoordinateError::LineOutOfBounds { index, line_count });
        }
        Ok(LineIndex::from_validated(index))
    }

    /// Converts a byte offset into a character position.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn byte_to_char(&self, offset: ByteOffset) -> TextRead<CharPosition> {
        let prefix = self.prefix(Measure::Bytes, offset.get() as u64)?;
        let prefix = prefix.expect("a validated byte offset splits no character");
        Ok(CharPosition::from_validated(prefix.chars as usize))
    }

    /// Converts a character position into a byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn char_to_byte(&self, position: CharPosition) -> TextRead<ByteOffset> {
        let prefix = self.prefix_at_char(position.get())?;
        Ok(ByteOffset::from_validated(prefix.bytes as usize))
    }

    /// Returns the line that holds a character position.
    ///
    /// The position behind the last line ending reports the index after the
    /// last line, as [`TextBuffer::char_to_line`](crate::TextBuffer::char_to_line) does.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn char_to_line(&self, position: CharPosition) -> TextRead<LineIndex> {
        let prefix = self.prefix_at_char(position.get())?;
        Ok(LineIndex::from_validated(prefix.breaks as usize))
    }

    /// Returns the first character position of a line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn line_start(&self, line: LineIndex) -> TextRead<CharPosition> {
        let prefix = self.prefix_at_line(line.get())?;
        Ok(CharPosition::from_validated(prefix.chars as usize))
    }

    /// Returns the source column of a character position inside its line.
    ///
    /// A position on a line terminator reports the column after the last
    /// character of the line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn char_to_column(&self, position: CharPosition) -> TextRead<SourceColumn> {
        let line = self.char_to_line(position)?;
        let column = position.get() - self.line_start(line)?.get();
        let len = if line.get() < self.line_count() {
            self.line_len_chars(line)?
        } else {
            0
        };
        Ok(SourceColumn::from_validated(column.min(len)))
    }

    /// Converts a line and a source column into a character position.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn column_to_char(&self, line: LineIndex, column: SourceColumn) -> TextRead<CharPosition> {
        Ok(CharPosition::from_validated(
            self.line_start(line)?.get() + column.get(),
        ))
    }

    /// Returns the sums in front of a line, in front of its terminator, and
    /// behind it.
    fn line_bounds(&self, line: LineIndex) -> TextRead<(Sums, Sums, Sums)> {
        let start = self.prefix_at_line(line.get())?;
        let total = self.total();
        if line.get() as u64 >= total.breaks {
            // The last line of a running load has no terminator yet.
            return Ok((start, total, total));
        }
        let end = self.prefix_at_line(line.get() + 1)?;
        let mut terminator = 1;
        if end.bytes - start.bytes >= 2 && self.read(end.bytes - 2..end.bytes - 1)? == b"\r" {
            terminator = 2;
        }
        let content = Sums {
            bytes: end.bytes - terminator,
            chars: end.chars - terminator,
            breaks: end.breaks - 1,
        };
        Ok((start, content, end))
    }

    /// Returns the text of one line without its terminator.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn line_text(&self, line: LineIndex) -> TextRead<String> {
        let (start, content, _) = self.line_bounds(line)?;
        self.read_text(start.bytes..content.bytes)
    }

    /// Returns the number of characters in one line, without its terminator.
    ///
    /// It reads the pages of both line ends, and no page between them.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn line_len_chars(&self, line: LineIndex) -> TextRead<usize> {
        let (start, content, _) = self.line_bounds(line)?;
        Ok((content.chars - start.chars) as usize)
    }

    /// Returns the text of one character range, with each line ending in it.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the read needs a page that the source does
    /// not hold.
    pub fn range_text(&self, range: CharRange) -> TextRead<String> {
        let start = self.prefix_at_char(range.start().get())?;
        let end = self.prefix_at_char(range.end().get())?;
        self.read_text(start.bytes..end.bytes)
    }

    /// Returns the complete text. It reads every page, so only a worker and a
    /// test call it.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`] when the source does not hold a page.
    pub fn text(&self) -> TextRead<String> {
        self.read_text(0..self.total().bytes)
    }

    /// Returns the pieces of the text in the order of a save.
    #[must_use]
    pub fn pieces(&self) -> Vec<PieceSpan> {
        let mut spans = Vec::new();
        let mut visit = |piece: &Piece| {
            spans.push(match piece {
                Piece::File { start, sums, .. } => {
                    PieceSpan::File(FileOffset::new(*start)..FileOffset::new(start + sums.bytes))
                }
                Piece::Added { text, start, sums } => PieceSpan::Added {
                    text: Arc::clone(text),
                    range: *start..start + sums.bytes as usize,
                },
            });
        };
        piece_tree::for_each(&self.state.body, &mut visit);
        self.tail(&self.state).iter().flatten().for_each(visit);
        spans
    }

    /// Applies one transaction as one state change and one undo step.
    ///
    /// # Errors
    ///
    /// The edit fails with [`NotResident`] when it needs a page that the
    /// source does not hold. The inner result is a [`PagedEditError`] when a
    /// range or the cursor falls outside the text, when the result has no
    /// final line terminator, or when the edit touches the end of a running
    /// load. The text stays unchanged in each case.
    pub fn apply(
        &mut self,
        transaction: &EditTransaction,
    ) -> TextRead<Result<BufferVersion, PagedEditError>> {
        let len_chars = self.len_chars();
        let cursor_before = transaction.cursor_before();
        if cursor_before.get() > len_chars {
            return Ok(Err(EditError::CursorOutOfBounds {
                position: cursor_before.get(),
                len_chars,
            }
            .into()));
        }
        let changes = transaction.changes();
        let last = changes
            .last()
            .expect("a transaction holds at least one change")
            .range();
        if last.end().get() > len_chars {
            return Ok(Err(EditError::RangeOutOfBounds {
                start: last.start().get(),
                end: last.end().get(),
                len_chars,
            }
            .into()));
        }
        if last.end().get() == len_chars {
            if self.loading {
                return Ok(Err(PagedEditError::LoadingEnd));
            }
            if !self.keeps_final_terminator(transaction)? {
                return Ok(Err(EditError::MissingFinalLineTerminator.into()));
            }
        }

        // Stage the complete state. A failed page read leaves the text as it is.
        let mut state = self.state.clone();
        if last.end().get() as u64 > piece_tree::sums(&state.body).chars {
            self.take_tail(&mut state);
        }
        let pages = self.pages();
        let mut body = state.body;
        let mut shift = 0_isize;
        let mut cursor_after = cursor_before;
        // The changes run in descending order, so each position stays valid.
        for change in changes.iter().rev() {
            let range = change.range();
            let (head, rest) = piece_tree::split(&body, pages, range.start().get() as u64)?;
            let (_, tail) = piece_tree::split(&rest, pages, range.len_chars() as u64)?;
            let added = Piece::added(change.replacement());
            let inserted: u64 = added.iter().map(|piece| piece.sums().chars).sum();
            shift += inserted as isize - range.len_chars() as isize;
            let head = added.into_iter().fold(head, piece_tree::push);
            body = piece_tree::concat(head, tail);
        }
        if let Some(change) = changes.last() {
            // The end of the last change, moved by every change in front of it.
            let end = change.range().end().get() as isize + shift;
            cursor_after = CharPosition::from_validated(end as usize);
        }
        state.body = body;

        self.history.truncate(self.applied);
        if self.saved.is_some_and(|saved| saved > self.applied) {
            self.saved = None;
        }
        self.history.push_back(Step {
            before: self.state.clone(),
            after: state.clone(),
            cursor_before,
            cursor_after,
        });
        self.applied += 1;
        if self.history.len() > UNDO_HISTORY_ENTRIES_MAX {
            self.history.pop_front();
            self.applied -= 1;
            self.saved = self.saved.and_then(|saved| saved.checked_sub(1));
        }
        self.state = state;
        self.version += 1;
        Ok(Ok(BufferVersion::from_number(self.version)))
    }

    /// Reports whether the text still ends with a line feed after a
    /// transaction whose last change reaches the end of the text.
    fn keeps_final_terminator(&self, transaction: &EditTransaction) -> TextRead<bool> {
        let mut end = self.len_chars();
        for change in transaction.changes().iter().rev() {
            if change.range().end().get() != end {
                break;
            }
            if !change.replacement().is_empty() {
                return Ok(change.replacement().ends_with('\n'));
            }
            end = change.range().start().get();
        }
        if end == 0 {
            return Ok(false);
        }
        let bytes = self.prefix_at_char(end)?.bytes;
        Ok(self.read(bytes - 1..bytes)? == b"\n")
    }

    /// Moves the tail of `state` into its body.
    fn take_tail(&self, state: &mut State) {
        for piece in self.tail(state).into_iter().flatten() {
            state.body = piece_tree::push(state.body.take(), piece);
        }
        if self.loading {
            state.tail_start = self.index.text_end().get();
            state.tail_chars_before = self.index.chars();
            state.tail_breaks_before = self.index.line_breaks();
            state.break_before_tail = self.index.ends_with_line_break();
        } else {
            state.open = false;
        }
    }

    /// Reverses the last applied transaction.
    ///
    /// Returns the cursor position in front of that transaction, or `None`
    /// when the history holds no further step.
    pub fn undo(&mut self) -> Option<CharPosition> {
        let step = self.history.get(self.applied.checked_sub(1)?)?;
        self.state = step.before.clone();
        self.applied -= 1;
        self.version += 1;
        Some(step.cursor_before)
    }

    /// Applies the transaction above the present history position again.
    ///
    /// Returns the cursor position behind that transaction, or `None` when
    /// the history holds no further step.
    pub fn redo(&mut self) -> Option<CharPosition> {
        let step = self.history.get(self.applied)?;
        self.state = step.after.clone();
        self.applied += 1;
        self.version += 1;
        Some(step.cursor_after)
    }
}

#[cfg(test)]
#[path = "paged_tests.rs"]
mod tests;
