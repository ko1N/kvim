//! The reads of buffer text and the pinned lines of the rope storage.
//!
//! Each read returns a [`TextRead`]. A read of a line outside the pinned lines
//! returns [`NotResident`](super::residency::NotResident). A buffer without
//! pins, such as a snapshot, never fails a read.

use std::ops::Range;

use ropey::RopeSlice;

use super::buffer::{BufferLines, TextBuffer};
use super::coordinates::{ByteOffset, CharPosition, CoordinateError, LineIndex, SourceColumn};
use super::residency::{NotResident, PAGE_BYTES, Resident, TextRead};
use super::transaction::CharRange;

impl TextBuffer {
    /// Pins the lines that the windows show, and one page on each side.
    ///
    /// The event loop owns the buffer and calls this with the visible line
    /// range of each window. A later read of a line outside the pinned lines
    /// returns [`NotResident`](crate::NotResident). A change moves the pinned
    /// lines with the text, and the lines that it inserts are resident.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::{NotResident, PAGE_BYTES, TextBuffer};
    ///
    /// let text = "line\n".repeat(PAGE_BYTES);
    /// let mut buffer = TextBuffer::from_text(&text);
    /// buffer.pin_lines(Some(0..40));
    ///
    /// let near = buffer.line_index(41).expect("the line exists");
    /// let far = buffer.line_index(buffer.line_count() - 1).expect("the line exists");
    /// assert_eq!(buffer.line_text(near).as_deref(), Ok("line"));
    /// assert_eq!(buffer.line_text(far), Err(NotResident));
    ///
    /// // A snapshot reads every line, so a worker repeats the read on it.
    /// assert_eq!(buffer.snapshot().line_text(far).as_deref(), Ok("line"));
    /// ```
    ///
    /// A large buffer ignores the call. Its owner pins pages of its page source.
    pub fn pin_lines(&mut self, visible: impl IntoIterator<Item = Range<usize>>) {
        if self.paged.is_some() {
            return;
        }
        let rope = &self.rope;
        let line_count = self.line_count();
        let ranges = visible
            .into_iter()
            .map(|lines| {
                let first = lines.start.min(line_count);
                let end = lines.end.clamp(first, line_count);
                let start_byte = rope.line_to_byte(first).saturating_sub(PAGE_BYTES);
                let end_byte = rope
                    .line_to_byte(end)
                    .saturating_add(PAGE_BYTES)
                    .min(rope.len_bytes());
                rope.byte_to_line(start_byte)..(rope.byte_to_line(end_byte) + 1).min(line_count)
            })
            .collect();
        self.resident = Resident::pinned(ranges);
    }

    /// Makes every line resident again.
    pub fn pin_all(&mut self) {
        self.resident = Resident::All;
    }

    /// Reports whether a read of each line of `lines` succeeds.
    ///
    /// A large buffer cannot know it without a read, so it reports `false` for
    /// each range that holds a line.
    #[must_use]
    pub fn is_resident(&self, lines: Range<usize>) -> bool {
        if self.paged.is_some() {
            return lines.start >= lines.end;
        }
        self.resident.holds(lines)
    }

    /// Returns a copy of the text without the undo history that keeps the pins.
    ///
    /// A compound change runs on the copy and applies as one transaction. The
    /// copy fails the reads that this buffer fails, unlike
    /// [`TextBuffer::snapshot`].
    #[must_use]
    pub fn draft(&self) -> Self {
        let mut draft = self.snapshot();
        draft.resident.clone_from(&self.resident);
        if let Some(paged) = &mut draft.paged {
            paged.start_draft();
        }
        draft
    }

    /// Returns the text that a save writes.
    ///
    /// Each line carries its own ending, and the last line always carries one.
    /// A buffer that holds no line writes no byte.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when a line is not resident.
    pub fn file_content(&self) -> TextRead<String> {
        match (&self.paged, self.lines) {
            (Some(paged), _) if paged.holds_no_line() => Ok(String::new()),
            (None, BufferLines::NoLine) => Ok(String::new()),
            _ => self.text(),
        }
    }

    /// Returns the complete buffer text, including every line terminator.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when a line is not resident.
    pub fn text(&self) -> TextRead<String> {
        if let Some(paged) = &self.paged {
            return paged.text();
        }
        self.resident.check(0..self.line_count())?;
        Ok(self.rope.chunks().collect())
    }

    /// Validates a byte offset against the buffer.
    ///
    /// # Errors
    ///
    /// The read fails with [`NotResident`](crate::NotResident) when the
    /// storage needs text that is not resident. The inner result is
    /// [`CoordinateError::ByteOutOfBounds`] beyond the buffer and
    /// [`CoordinateError::ByteSplitsCharacter`] inside a character.
    pub fn byte_offset(&self, offset: usize) -> TextRead<Result<ByteOffset, CoordinateError>> {
        if let Some(paged) = &self.paged {
            return paged.byte_offset(offset);
        }
        let len_bytes = self.rope.len_bytes();
        if offset > len_bytes {
            return Ok(Err(CoordinateError::ByteOutOfBounds { offset, len_bytes }));
        }
        // The rope rounds a byte inside a character down to that character, so
        // the round trip proves the boundary.
        if self.rope.char_to_byte(self.rope.byte_to_char(offset)) != offset {
            return Ok(Err(CoordinateError::ByteSplitsCharacter { offset }));
        }
        Ok(Ok(ByteOffset::from_validated(offset)))
    }

    /// Validates a character position against the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinateError::CharOutOfBounds`] beyond the buffer.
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
    /// The read fails with [`NotResident`](crate::NotResident) when the line
    /// is not resident. The inner result is
    /// [`CoordinateError::ColumnOutOfBounds`] beyond the line content.
    pub fn source_column(
        &self,
        line: LineIndex,
        column: usize,
    ) -> TextRead<Result<SourceColumn, CoordinateError>> {
        let line_len_chars = self.line_len_chars(line)?;
        if column > line_len_chars {
            return Ok(Err(CoordinateError::ColumnOutOfBounds {
                column,
                line_len_chars,
            }));
        }
        Ok(Ok(SourceColumn::from_validated(column)))
    }

    /// Converts a byte offset into a character position.
    ///
    /// The rope converts a position from its tree, so this storage never fails
    /// a conversion. The paged storage can need a page for it.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the storage needs text
    /// that is not resident.
    pub fn byte_to_char(&self, offset: ByteOffset) -> TextRead<CharPosition> {
        if let Some(paged) = &self.paged {
            return paged.byte_to_char(offset);
        }
        Ok(CharPosition::from_validated(
            self.rope.byte_to_char(offset.get()),
        ))
    }

    /// Converts a character position into a byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the storage needs text
    /// that is not resident.
    pub fn char_to_byte(&self, position: CharPosition) -> TextRead<ByteOffset> {
        if let Some(paged) = &self.paged {
            return paged.char_to_byte(position);
        }
        Ok(ByteOffset::from_validated(
            self.rope.char_to_byte(position.get()),
        ))
    }

    /// Returns the line that holds a character position.
    ///
    /// The position after the terminator of the last line lies behind every
    /// line, so it reports the index after the last line. That index is the
    /// end-of-text position that the language-server protocol expects, and it
    /// is not a line that [`TextBuffer::line_index`] accepts. Every caller that
    /// places a cursor clamps the line against [`TextBuffer::line_count`].
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the storage needs text
    /// that is not resident.
    pub fn char_to_line(&self, position: CharPosition) -> TextRead<LineIndex> {
        if let Some(paged) = &self.paged {
            return paged.char_to_line(position);
        }
        Ok(LineIndex::from_validated(
            self.rope.char_to_line(position.get()),
        ))
    }

    /// Returns the first character position of a line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the storage needs text
    /// that is not resident.
    pub fn line_start(&self, line: LineIndex) -> TextRead<CharPosition> {
        if let Some(paged) = &self.paged {
            return paged.line_start(line);
        }
        Ok(CharPosition::from_validated(
            self.rope.line_to_char(line.get()),
        ))
    }

    /// Returns the source column of a character position inside its line.
    ///
    /// A position on a line terminator reports the column after the last
    /// character of the line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the line is not
    /// resident.
    pub fn char_to_column(&self, position: CharPosition) -> TextRead<SourceColumn> {
        if let Some(paged) = &self.paged {
            return paged.char_to_column(position);
        }
        let line = self.char_to_line(position)?;
        let start = self.line_start(line)?.get();
        let column = position.get() - start;
        Ok(SourceColumn::from_validated(
            column.min(self.line_len_chars(line)?),
        ))
    }

    /// Converts a line and a source column into a character position.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the storage needs text
    /// that is not resident.
    pub fn column_to_char(&self, line: LineIndex, column: SourceColumn) -> TextRead<CharPosition> {
        Ok(CharPosition::from_validated(
            self.line_start(line)?.get() + column.get(),
        ))
    }

    /// Returns the text of one line without its terminator.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the line is not
    /// resident.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    ///
    /// let buffer = TextBuffer::from_text("one\r\ntwo\r\n");
    /// let line = buffer.line_index(0).expect("the first line exists");
    /// assert_eq!(buffer.line_text(line).as_deref(), Ok("one"));
    /// ```
    pub fn line_text(&self, line: LineIndex) -> TextRead<String> {
        if let Some(paged) = self.paged_lines(line) {
            return paged?.line_text(line);
        }
        Ok(self.line_slice(line)?.into())
    }

    /// Returns the characters of `columns` of one line, without its
    /// terminator.
    ///
    /// A column behind the line end reads nothing, so the result can be
    /// shorter than the range. A frame reads the visible part of a long line
    /// with it, and the paged storage then reads no other page of the line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the text of the range
    /// is not resident.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    ///
    /// let buffer = TextBuffer::from_text("one two\r\nthree\r\n");
    /// let line = buffer.line_index(0).expect("the first line exists");
    /// assert_eq!(buffer.line_part(line, 4..100).as_deref(), Ok("two"));
    /// assert_eq!(buffer.line_part(line, 8..100).as_deref(), Ok(""));
    /// ```
    pub fn line_part(&self, line: LineIndex, columns: Range<usize>) -> TextRead<String> {
        if let Some(paged) = self.paged_lines(line) {
            return paged?.line_part(line, columns);
        }
        let slice = self.line_slice(line)?;
        let len = slice.len_chars();
        let start = columns.start.min(len);
        Ok(slice.slice(start..columns.end.clamp(start, len)).into())
    }

    /// Returns the number of characters in one line, without its terminator.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the line is not
    /// resident.
    pub fn line_len_chars(&self, line: LineIndex) -> TextRead<usize> {
        if let Some(paged) = self.paged_lines(line) {
            return paged?.line_len_chars(line);
        }
        Ok(self.line_slice(line)?.len_chars())
    }

    /// Reports whether one line holds ASCII characters only.
    ///
    /// A caller that segments the line into grapheme clusters uses this as a
    /// fast path, because every ASCII character is its own cluster. The check
    /// reads the stored chunks and allocates nothing, unlike
    /// [`TextBuffer::line_text`]. `core` holds no segmentation table, so the
    /// segmentation itself belongs to the caller. See `docs/text-model.md`.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the line is not
    /// resident.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::TextBuffer;
    ///
    /// let buffer = TextBuffer::from_text("one\ntw\u{f6}\n");
    /// let first = buffer.line_index(0).expect("the first line exists");
    /// let second = buffer.line_index(1).expect("the second line exists");
    /// assert_eq!(buffer.line_is_ascii(first), Ok(true));
    /// assert_eq!(buffer.line_is_ascii(second), Ok(false));
    /// ```
    pub fn line_is_ascii(&self, line: LineIndex) -> TextRead<bool> {
        if let Some(paged) = self.paged_lines(line) {
            return Ok(paged?.line_text(line)?.is_ascii());
        }
        Ok(self.line_slice(line)?.chunks().all(str::is_ascii))
    }

    /// Returns the text of one character range, with each line ending in it.
    ///
    /// The range must come from this text state.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when a line of the range is
    /// not resident.
    pub fn range_text(&self, range: CharRange) -> TextRead<String> {
        let (start, end) = (range.start().get(), range.end().get());
        if let Some(paged) = &self.paged {
            if start < end && paged.is_loading() {
                let last = paged.char_position(end - 1).map_err(|_| NotResident)?;
                let _complete = self.paged_lines(paged.char_to_line(last)?).transpose()?;
            }
            return paged.range_text(range);
        }
        if start < end {
            let first = self.rope.char_to_line(start);
            let last = self.rope.char_to_line(end - 1);
            self.resident.check(first..last + 1)?;
        }
        Ok(self.rope.slice(start..end).into())
    }

    fn line_slice(&self, line: LineIndex) -> TextRead<RopeSlice<'_>> {
        self.resident.check(line.get()..line.get() + 1)?;
        let slice = self.rope.line(line.get());
        let mut end = slice.len_chars();
        if end > 0 && slice.char(end - 1) == '\n' {
            end -= 1;
            if end > 0 && slice.char(end - 1) == '\r' {
                end -= 1;
            }
        }
        Ok(slice.slice(..end))
    }
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
