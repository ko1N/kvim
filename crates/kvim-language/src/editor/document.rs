//! The document values that the language service exchanges with the editor.
//!
//! `kvim-lsp` owns the neutral protocol values. This file adds the values that
//! need a buffer revision or a markup document, and the conversions between a
//! [`TextBuffer`] and the protocol coordinates. Every conversion is pure, so
//! the terminal event loop can run it between two frames.
//!
//! Every published value carries the [`BufferRevision`] that produced it. A
//! value for an obsolete revision is rejected before publication and never
//! applied. See `docs/language-services.md`.

use std::path::{Path, PathBuf};

use kvim_core::{
    BufferRevision, BufferVersion, CharPosition, CharRange, EditTransaction, LineIndex, TextBuffer,
    TextChange, TextRead,
};
use kvim_lsp::{ContentChange, Diagnostic, DocumentPosition, LspError, SourceSpan, TextEdit};

use super::markup::MarkupDocument;

/// Whether the server of one diagnostic set still owes a report for a text.
///
/// The session states this, because only the session knows whether its server
/// sends findings by itself or waits to be asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportState {
    /// kvim asks the server for no report, so none is ever owed. A server that
    /// publishes by itself may send nothing for a text whose findings did not
    /// change.
    Unrequested,
    /// kvim asks the server, and no report arrived yet, or the last request
    /// failed.
    Owed,
    /// The newest report covers this buffer revision.
    Covered(BufferRevision),
}

impl ReportState {
    /// Reports whether the server still owes a report for `current`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_core::BufferRevision;
    /// use kvim_language::ReportState;
    ///
    /// let text = BufferRevision::default();
    /// assert!(ReportState::Owed.is_owed(text));
    /// assert!(!ReportState::Unrequested.is_owed(text));
    /// assert!(!ReportState::Covered(text).is_owed(text));
    /// ```
    #[must_use]
    pub fn is_owed(self, current: impl Into<BufferRevision>) -> bool {
        match self {
            Self::Unrequested => false,
            Self::Owed => true,
            Self::Covered(revision) => revision != current.into(),
        }
    }
}

/// The complete diagnostics of one document revision.
///
/// The set is decoration. It never changes source text, a line mapping, or the
/// cursor position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticSet {
    path: PathBuf,
    revision: BufferRevision,
    diagnostics: Vec<Diagnostic>,
    report: ReportState,
}

impl DiagnosticSet {
    /// Creates a set and orders it by position, so navigation is deterministic.
    #[must_use]
    pub(super) fn new(
        path: PathBuf,
        revision: BufferRevision,
        mut diagnostics: Vec<Diagnostic>,
        report: ReportState,
    ) -> Self {
        diagnostics.sort_by(|left, right| {
            (left.span.start, left.span.end, left.severity)
                .cmp(&(right.span.start, right.span.end, right.severity))
                .then_with(|| left.message.cmp(&right.message))
        });
        Self {
            path,
            revision,
            diagnostics,
            report,
        }
    }

    /// Returns whether the server of this set still owes a report.
    #[must_use]
    pub const fn report(&self) -> ReportState {
        self.report
    }

    /// Returns the document that the diagnostics describe.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the complete buffer revision that produced the diagnostics.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the buffer version that produced the diagnostics.
    #[must_use]
    pub const fn version(&self) -> BufferVersion {
        self.revision.version()
    }

    /// Returns the diagnostics in ascending position order.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Reports whether the set still describes the current buffer version.
    ///
    /// The event loop asks before it publishes, so an obsolete set never
    /// reaches visible state.
    #[must_use]
    pub fn is_current(&self, current: impl Into<BufferRevision>) -> bool {
        self.revision == current.into()
    }
}

/// The markup language that a server declared for one text.
///
/// The protocol names exactly two kinds. A reader that shows markdown as it
/// stands keeps every character. A reader that parses plain text as markdown
/// removes the characters that mark up a document, so the two kinds must stay
/// apart. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkupKind {
    /// The text carries no markup, and a reader shows it unchanged.
    PlainText,
    /// The text carries CommonMark markup.
    Markdown,
}

impl MarkupKind {
    /// Returns the kind of one protocol name.
    ///
    /// The protocol defines `plaintext` and `markdown` only. An unknown name
    /// answers `None`, so the caller chooses the kind that loses no character.
    #[must_use]
    pub(super) fn from_protocol(name: &str) -> Option<Self> {
        match name {
            "plaintext" => Some(Self::PlainText),
            "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    /// Returns the one kind that covers this kind and `other`.
    ///
    /// Plain text decides the pair. Markdown that a reader shows unchanged
    /// keeps every character, and plain text that a parser reads as markdown
    /// loses characters, so the pair takes the safe kind.
    #[must_use]
    pub(super) const fn merged(self, other: Self) -> Self {
        match (self, other) {
            (Self::Markdown, Self::Markdown) => Self::Markdown,
            _ => Self::PlainText,
        }
    }
}

/// One text, the markup that covers it, and the document of that markup.
///
/// The session names the document where the answer of the server arrives,
/// because the code of a fence takes the Tree-sitter highlight of its language
/// and the terminal event loop must never run that work.
///
/// A text of plain text carries an empty document. A markdown parse of a plain
/// text removes the characters that mark up a document, so no reader may parse
/// such a text. See `docs/language-services.md`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkupText {
    /// The markup language of the text.
    pub kind: MarkupKind,
    /// The text, exactly as the server wrote it.
    pub text: String,
    /// The blocks of the text, with the code of each fence named.
    pub document: MarkupDocument,
}

/// The complete formatter answer for one document version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormatEdits {
    path: PathBuf,
    revision: BufferRevision,
    edits: Vec<TextEdit>,
}

impl FormatEdits {
    /// Creates the answer and orders the edits by position.
    #[must_use]
    pub(super) fn new(
        path: PathBuf,
        revision: impl Into<BufferRevision>,
        mut edits: Vec<TextEdit>,
    ) -> Self {
        edits.sort_by_key(|edit| (edit.span.start, edit.span.end));
        Self {
            path,
            revision: revision.into(),
            edits,
        }
    }

    /// Returns the document that the formatter answered for.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the complete buffer revision that produced the edits.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the buffer version that produced the edits.
    #[must_use]
    pub const fn version(&self) -> BufferVersion {
        self.revision.version()
    }

    /// Returns the edits in ascending position order.
    #[must_use]
    pub fn edits(&self) -> &[TextEdit] {
        &self.edits
    }

    /// Builds one undoable transaction for the current buffer.
    ///
    /// The complete formatter answer becomes one transaction, so one undo
    /// reverses a complete format. `None` reports that the buffer already
    /// matches the formatter and needs no change.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::StaleVersion`] when the buffer changed after the
    /// request, and [`LspError::MalformedResponse`] when one edit does not
    /// address the exact buffer text or two edits overlap. The read fails with
    /// [`NotResident`](kvim_core::NotResident) for text that is not resident.
    pub fn transaction(
        &self,
        buffer: &TextBuffer,
        cursor: CharPosition,
    ) -> TextRead<Result<Option<EditTransaction>, LspError>> {
        if buffer.revision() != self.revision {
            return Ok(Err(LspError::StaleVersion));
        }
        if self.edits.is_empty() {
            return Ok(Ok(None));
        }
        let mut changes = Vec::with_capacity(self.edits.len());
        for edit in &self.edits {
            let range = match buffer_range(edit.span, buffer)? {
                Ok(range) => range,
                Err(error) => return Ok(Err(error)),
            };
            // The answer is new text, so its lines take the ending of the buffer.
            let text = buffer.line_ending().ending_lines(&edit.text);
            changes.push(TextChange::replace(range, text.into_owned()));
        }
        end_the_last_line(buffer, &mut changes)?;
        Ok(EditTransaction::new(cursor, changes)
            .map(Some)
            .map_err(|_| LspError::MalformedResponse))
    }
}

/// Adds the line ending of the buffer to changes that would leave none.
///
/// The text of a buffer always ends with a line ending. A server can send a new
/// end of the document without one, and the format must not be lost for that.
/// `changes` ascend and do not overlap.
fn end_the_last_line(buffer: &TextBuffer, changes: &mut [TextChange]) -> TextRead<()> {
    let len_chars = buffer.len_chars();
    // Walk back from the end of the text to the last character of the result.
    let mut end = len_chars;
    let mut last = None;
    for change in changes.iter().rev() {
        if change.range().end().get() < end {
            break;
        }
        last = change.replacement().chars().next_back();
        if last.is_some() {
            break;
        }
        end = change.range().start().get();
    }
    if last.is_none() {
        let range = end.checked_sub(1).and_then(|start| {
            let start = buffer.char_position(start).ok()?;
            let end = buffer.char_position(end).ok()?;
            CharRange::new(start, end).ok()
        });
        if let Some(range) = range {
            last = buffer.range_text(range)?.chars().next_back();
        }
    }
    if last == Some('\n') {
        return Ok(());
    }
    // Only a change that reaches the end of the text can remove its ending.
    if let Some(change) = changes.last_mut() {
        let text = format!("{}{}", change.replacement(), buffer.line_ending().as_str());
        *change = TextChange::replace(change.range(), text);
    }
    Ok(())
}

/// Returns the protocol position of one buffer character.
///
/// The protocol counts a lone carriage return as a line end, and the buffer
/// does not. This function and [`buffer_position`] convert between the two.
///
/// The buffer bound of `settings` keeps every line index and every byte column
/// inside the 32-bit protocol range.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_language::document_position;
/// use kvim_settings::FileSettings;
///
/// let buffer = TextBuffer::from_text("let value = 1;\n", kvim_core::BufferBytesMax::default())?;
/// let cursor = buffer.char_position(4).expect("the position exists");
/// assert_eq!(document_position(&buffer, cursor).unwrap().byte_column, 4);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn document_position(
    buffer: &TextBuffer,
    position: CharPosition,
) -> TextRead<DocumentPosition> {
    let line = buffer.char_to_line(position)?;
    let returns = buffer.lone_carriage_returns();
    let before = returns.partition_point(|at| *at < position);
    let mut start = buffer.line_start(line)?.get();
    if let Some(last) = before.checked_sub(1) {
        start = start.max(returns[last].get() + 1);
    }
    let start = buffer
        .char_position(start)
        .expect("a line start at or before the position is inside the buffer");
    let byte_column = buffer.char_to_byte(position)?.get() - buffer.char_to_byte(start)?.get();
    let line = line.get() + before;
    debug_assert!(
        u32::try_from(line).is_ok() && u32::try_from(byte_column).is_ok(),
        "the file size bound of settings keeps every buffer offset below 32 bits"
    );
    Ok(DocumentPosition::new(
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(byte_column).unwrap_or(u32::MAX),
    ))
}

/// Converts one protocol position into a validated buffer position.
///
/// # Errors
///
/// Returns [`LspError::MalformedResponse`] when the column falls inside a
/// character. A column behind the end of its line means that end, in front of
/// the line ending, as the protocol defines. A line behind the text means the
/// end of the text, as in Neovim: some servers name the whole document with an
/// end far behind it.
pub fn buffer_position(
    position: DocumentPosition,
    buffer: &TextBuffer,
) -> TextRead<Result<CharPosition, LspError>> {
    let (Ok(index), Ok(column)) = (
        usize::try_from(position.line),
        usize::try_from(position.byte_column),
    ) else {
        return Ok(Err(LspError::MalformedResponse));
    };
    let Some((start_byte, end_byte)) = protocol_line(buffer, index)? else {
        return Ok(buffer
            .char_position(buffer.len_chars())
            .map_err(|_| LspError::MalformedResponse));
    };
    // The column stays inside its own line, so a large column cannot address
    // the line ending or the following lines.
    let column = column.min(end_byte - start_byte);
    let Ok(offset) = buffer.byte_offset(start_byte + column)? else {
        return Ok(Err(LspError::MalformedResponse));
    };
    Ok(Ok(buffer.byte_to_char(offset)?))
}

/// Converts one protocol range into a validated buffer range.
///
/// Each position stays inside the buffer text, so a wrong or hostile answer
/// cannot address text outside the buffer.
///
/// # Errors
///
/// Returns [`LspError::MalformedResponse`] for a descending range or for a
/// column inside a character.
pub fn buffer_range(
    span: SourceSpan,
    buffer: &TextBuffer,
) -> TextRead<Result<CharRange, LspError>> {
    let (start, end) = match (
        buffer_position(span.start, buffer)?,
        buffer_position(span.end, buffer)?,
    ) {
        (Ok(start), Ok(end)) => (start, end),
        (Err(error), _) | (_, Err(error)) => return Ok(Err(error)),
    };
    Ok(CharRange::new(start, end).map_err(|_| LspError::MalformedResponse))
}

/// Returns the byte range of one protocol line, with its line end.
///
/// Returns `None` for a line that the buffer does not hold.
fn protocol_line(buffer: &TextBuffer, index: usize) -> TextRead<Option<(usize, usize)>> {
    let returns = buffer.lone_carriage_returns();
    // The protocol line that follows lone carriage return `n` rises with `n`.
    let follows =
        |n: usize| -> TextRead<usize> { Ok(buffer.char_to_line(returns[n])?.get() + n + 1) };
    let (mut low, mut high) = (0, returns.len());
    while low < high {
        let middle = low + (high - low) / 2;
        if follows(middle)? <= index {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    // `low` counts the lone carriage returns in front of the protocol line.
    let (line, start) = match low.checked_sub(1) {
        Some(last) if follows(last)? == index => (
            buffer.char_to_line(returns[last])?,
            buffer.char_to_byte(returns[last])?.get() + 1,
        ),
        // The text ends with a line ending, so the protocol holds one empty
        // line behind the last buffer line. Its only position is the end.
        _ if index - low == buffer.line_count() => {
            let end = buffer.len_bytes();
            return Ok(Some((end, end)));
        }
        _ => {
            let Ok(line) = buffer.line_index(index - low) else {
                return Ok(None);
            };
            (line, buffer.char_to_byte(buffer.line_start(line)?)?.get())
        }
    };
    // A later lone carriage return of the same line ends the protocol line.
    let end = match returns.get(low) {
        Some(at) if buffer.char_to_line(*at)? == line => buffer.char_to_byte(*at)?.get() + 1,
        _ => line_end_byte(buffer, line)?,
    };
    Ok(Some((start, end)))
}

/// Returns the byte after the last byte of one line, including its terminator.
fn line_end_byte(buffer: &TextBuffer, line: LineIndex) -> TextRead<usize> {
    Ok(match buffer.line_index(line.get() + 1) {
        Ok(next) => buffer.char_to_byte(buffer.line_start(next)?)?.get(),
        Err(_) => buffer.len_bytes(),
    })
}

/// Returns one protocol span in buffer lines and buffer byte columns.
///
/// The two differ only behind a lone carriage return, which the protocol counts
/// as a line end. A span that the buffer does not hold stays as it is. A caller
/// that draws a span of a server against buffer lines uses this.
pub fn buffer_span(span: SourceSpan, buffer: &TextBuffer) -> TextRead<SourceSpan> {
    if buffer.lone_carriage_returns().is_empty() {
        return Ok(span);
    }
    let convert = |position| -> TextRead<Option<DocumentPosition>> {
        let Ok(at) = buffer_position(position, buffer)? else {
            return Ok(None);
        };
        let line = buffer.char_to_line(at)?;
        let start = buffer.char_to_byte(buffer.line_start(line)?)?.get();
        let column = buffer.char_to_byte(at)?.get() - start;
        Ok(u32::try_from(line.get())
            .ok()
            .zip(u32::try_from(column).ok())
            .map(|(line, column)| DocumentPosition::new(line, column)))
    };
    Ok(match (convert(span.start)?, convert(span.end)?) {
        (Some(start), Some(end)) => SourceSpan::new(start, end),
        _ => span,
    })
}

/// Derives the incremental changes of one applied edit transaction.
///
/// The caller passes the buffer as it was before the transaction, because every
/// change of a transaction addresses that text. The changes descend, so each
/// later change keeps the coordinates that the earlier changes already left
/// untouched. This is the order that the protocol requires for one
/// notification.
///
/// The call has no count bound (D-022): the transaction that the buffer accepted
/// is the transaction that the server receives.
///
/// # Errors
///
/// The function never fails today. The result type keeps the signature stable for
/// a later conversion that can refuse a range.
pub fn content_changes(
    before: &TextBuffer,
    transaction: &EditTransaction,
) -> TextRead<Result<Vec<ContentChange>, LspError>> {
    let changes = transaction.changes();
    let mut content = Vec::with_capacity(changes.len());
    for change in changes.iter().rev() {
        content.push(ContentChange {
            span: SourceSpan::new(
                document_position(before, change.range().start())?,
                document_position(before, change.range().end())?,
            ),
            text: change.replacement().to_owned(),
        });
    }
    Ok(Ok(content))
}
