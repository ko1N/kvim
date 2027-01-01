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

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use thiserror::Error;

use super::buffer::{BufferGeneration, BufferRevision, BufferVersion, EditError, LineEnding};
use super::coordinates::{ByteOffset, CharPosition, CoordinateError, LineIndex, SourceColumn};
use super::page_index::{FileOffset, PageIndex, PageIndexError, PageNumber, PageSummary};
use super::page_lines::LineTables;
use super::paged_edit::Edits;
use super::paged_files::FileSide;
use super::piece::{PageSource, Pages, Piece, Sums};
use super::piece_tree::{self, Tree};
use super::residency::{NotResident, TextRead};
use super::transaction::CharRange;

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
pub(super) struct State {
    pub(super) body: Tree,
    /// The file offset at which the tail starts.
    pub(super) tail_start: u64,
    /// The characters and the line breaks of the file in front of the tail.
    pub(super) tail_chars_before: u64,
    pub(super) tail_breaks_before: u64,
    /// Whether the byte in front of the tail is a line feed.
    pub(super) break_before_tail: bool,
    /// Whether the tail still follows the file. An edit behind the complete
    /// load moves the tail into the body and closes it.
    pub(super) open: bool,
    /// Whether the buffer holds no line, as after a linewise delete of every
    /// line. The text is then one line ending, and a save writes no byte.
    pub(super) no_line: bool,
    /// The number of the file whose bytes the state names.
    pub(super) file: u32,
}

#[derive(Clone, Copy)]
pub(super) enum Measure {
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
    /// The page index, the source, the load mark, and the line tables of the
    /// file that `state` names. The other files wait in `others`.
    pub(super) index: PageIndex,
    pub(super) source: Arc<dyn PageSource>,
    pub(super) state: State,
    /// Whether the index still grows.
    pub(super) loading: bool,
    /// The files of the other text states of the undo history, by number.
    pub(super) others: BTreeMap<u32, FileSide>,
    /// The number of the file that the index and the source belong to.
    pub(super) file: u32,
    /// The number of the newest file.
    pub(super) newest: u32,
    line_ending: LineEnding,
    /// The line ending that a file without a final one gets behind the tail.
    ending: Piece,
    pub(super) generation: BufferGeneration,
    pub(super) version: u64,
    /// The number of version steps that the load made, and no edit.
    load_steps: u64,
    /// The undo history and the ranges of the last change.
    pub(super) edits: Edits,
    /// The line tables of the pages that the last reads touched. The copies of
    /// the text share them.
    pub(super) lines: Arc<LineTables>,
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
                no_line: false,
                file: 0,
            },
            loading: true,
            others: BTreeMap::new(),
            file: 0,
            newest: 0,
            line_ending,
            ending,
            generation: BufferGeneration::default(),
            version: 0,
            load_steps: 0,
            edits: Edits::new(),
            lines: Arc::default(),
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
        self.load_steps += 1;
        Ok(())
    }

    /// Ends the load. A file without a final line ending gets one.
    pub fn finish_load(&mut self) {
        if self.loading {
            self.loading = false;
            self.version += 1;
            self.load_steps += 1;
        }
    }

    /// Returns the revision of the text without the steps of the load.
    ///
    /// The load appends text, and no existing position moves. So a result for
    /// an older state of the load still fits the text while this value is
    /// equal.
    #[must_use]
    pub const fn edit_revision(&self) -> BufferRevision {
        BufferRevision::new(
            self.generation,
            BufferVersion::from_number(self.version - self.load_steps),
        )
    }

    /// Takes the page index and the load state of a newer state of the same
    /// load.
    ///
    /// A worker runs a command on a copy of the text while the load goes on.
    /// The result then gets the pages that arrived meanwhile.
    pub fn adopt_load(&mut self, newer: &Self) {
        debug_assert!(
            newer.index.page_count() >= self.index.page_count(),
            "the index of one load only grows"
        );
        let steps = newer.load_steps.saturating_sub(self.load_steps);
        if let Some(side) = self.others.get_mut(&newer.file) {
            // The command left the file of the load, which grows in its place.
            side.index = newer.index.clone();
            side.loading = newer.loading;
        } else if self.file == newer.file {
            self.index = newer.index.clone();
            self.loading = newer.loading;
        }
        self.version += steps;
        self.load_steps += steps;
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
            others: BTreeMap::new(),
            file: self.file,
            newest: self.newest,
            line_ending: self.line_ending,
            ending: self.ending.clone(),
            generation: self.generation,
            version: self.version,
            load_steps: self.load_steps,
            edits: Edits::detached(),
            lines: Arc::clone(&self.lines),
        }
    }

    /// Returns a read-only copy of the present text with the same page source.
    pub(super) fn copy(&self) -> Self {
        self.snapshot(Arc::clone(&self.source))
    }

    /// Replaces the page source, and keeps the text and the undo history.
    ///
    /// A worker runs a command over the text with a source that waits for each
    /// page. The event loop then gives the text its own source again.
    pub fn set_page_source(&mut self, source: Arc<dyn PageSource>) {
        self.source = source;
    }

    /// Returns the page source of the text, so an older state of it can read
    /// the pages of this one.
    #[must_use]
    pub fn page_source(&self) -> Arc<dyn PageSource> {
        Arc::clone(&self.source)
    }

    /// Starts the text as a complete replacement of another one.
    pub(super) const fn restart(&mut self, generation: BufferGeneration) {
        self.generation = generation;
        self.version = 0;
    }

    /// Returns the line ending that the load added behind the last line.
    pub(super) fn added_line_ending(&self) -> Option<LineEnding> {
        (!self.loading && !self.index.ends_with_line_break()).then_some(self.line_ending)
    }

    /// Returns the length of the text that a save writes, in bytes.
    #[must_use]
    pub fn logical_len_bytes(&self) -> usize {
        if self.state.no_line {
            0
        } else {
            self.len_bytes()
        }
    }

    /// Reports whether the buffer holds no line. A save then writes no byte.
    #[must_use]
    pub const fn holds_no_line(&self) -> bool {
        self.state.no_line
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
        self.edits.is_modified()
    }

    /// Records the present state as the saved state.
    pub const fn mark_saved(&mut self) {
        self.edits.mark_saved();
    }

    pub(super) fn pages(&self) -> Pages<'_> {
        Pages {
            index: &self.index,
            source: &*self.source,
            lines: &self.lines,
        }
    }

    /// Returns the pieces behind the body of `state`: the file part of the
    /// tail, and the line ending that the load added.
    pub(super) fn tail(&self, state: &State) -> [Option<Piece>; 2] {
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

    pub(super) fn total(&self) -> Sums {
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
        self.prefix_in(&self.state, measure, target)
    }

    /// Returns the sums in front of one position of `state`.
    pub(super) fn prefix_in(
        &self,
        state: &State,
        measure: Measure,
        target: u64,
    ) -> TextRead<Option<Sums>> {
        let pages = self.pages();
        let body = &state.body;
        let mut before = piece_tree::sums(body);
        if target <= measure.of(before) {
            return match measure {
                Measure::Bytes => piece_tree::prefix_at_byte(body, pages, target),
                Measure::Chars => piece_tree::prefix_at_char(body, pages, target).map(Some),
                Measure::Breaks => piece_tree::prefix_at_break(body, pages, target).map(Some),
            };
        }
        for piece in self.tail(state).iter().flatten() {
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

    pub(super) fn prefix_at_char(&self, chars: usize) -> TextRead<Sums> {
        let prefix = self.prefix(Measure::Chars, chars as u64)?;
        Ok(prefix.expect("a character position splits no character"))
    }

    /// Returns the sums of the text in front of a line.
    pub(super) fn prefix_at_line(&self, line: usize) -> TextRead<Sums> {
        if line == 0 {
            return Ok(Sums::default());
        }
        let prefix = self.prefix(Measure::Breaks, line as u64)?;
        Ok(prefix.expect("a line break splits no character"))
    }

    /// Returns the bytes of one byte range of the text.
    pub(super) fn read(&self, range: Range<u64>) -> TextRead<Vec<u8>> {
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

    pub(super) fn read_text(&self, range: Range<u64>) -> TextRead<String> {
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
        if self.state.no_line {
            return spans;
        }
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
}

#[cfg(test)]
#[path = "paged_tests.rs"]
mod tests;
