//! The paged storage behind the buffer interface.
//!
//! A [`TextBuffer`] of a large file holds a [`PagedText`] and an empty rope.
//! Each method of the buffer reads the paged storage then. A caller reads and
//! edits both storages through the same methods (`docs/large-files.md`).

use std::sync::Arc;

use super::buffer::{BufferRevision, BufferVersion, EditError, TextBuffer};
use super::coordinates::LineIndex;
use super::history::UndoStepId;
use super::paged::{PagedEditError, PagedText};
use super::piece::PageSource;
use super::residency::{NotResident, TextRead};
use super::transaction::{EditTransaction, TransactionError};

impl TextBuffer {
    /// Creates the buffer of a large file over its paged storage.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use kvim_core::{LineEnding, MemoryPages, PagedText, TextBuffer};
    ///
    /// let pages = MemoryPages::new(b"one\ntwo\n");
    /// let mut paged = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    /// paged.finish_load();
    ///
    /// let buffer = TextBuffer::paged(paged);
    /// assert!(buffer.is_large());
    /// assert_eq!(buffer.line_count(), 2);
    /// let line = buffer.line_index(1).expect("the line exists");
    /// assert_eq!(buffer.line_text(line).as_deref(), Ok("two"));
    /// ```
    #[must_use]
    pub fn paged(text: PagedText) -> Self {
        let mut buffer = Self::from_text("");
        buffer.paged = Some(Box::new(text));
        buffer
    }

    /// Reports whether the buffer holds the paged storage of a large file.
    #[must_use]
    pub const fn is_large(&self) -> bool {
        self.paged.is_some()
    }

    /// Returns the paged storage of a large buffer.
    #[must_use]
    pub fn paged_text(&self) -> Option<&PagedText> {
        self.paged.as_deref()
    }

    /// Returns the paged storage of a large buffer for its owner.
    ///
    /// The owner appends the pages of the load to the index, ends the load,
    /// and replaces the page source.
    pub fn paged_text_mut(&mut self) -> Option<&mut PagedText> {
        self.paged.as_deref_mut()
    }

    /// Returns a copy of a large buffer that reads through another page source.
    ///
    /// The copy keeps the undo history. A worker runs a command on it with a
    /// source that waits for each page. A whole file returns a plain copy.
    #[must_use]
    pub fn with_page_source(&self, source: Arc<dyn PageSource>) -> Self {
        let mut copy = self.clone();
        if let Some(paged) = &mut copy.paged {
            paged.set_page_source(source);
        }
        copy
    }

    /// Returns the revision of the text without the steps of a running load.
    ///
    /// A whole file returns [`TextBuffer::revision`]. The load of a large file
    /// appends text and moves no position, so a result that a worker made for
    /// an older state of the load still fits while this value is equal.
    #[must_use]
    pub fn edit_revision(&self) -> BufferRevision {
        match &self.paged {
            Some(paged) => paged.edit_revision(),
            None => self.revision(),
        }
    }

    /// Reports whether a read or an edit reached the end of a running load.
    ///
    /// The last line of the loaded part can still grow, so a read of it returns
    /// [`NotResident`], and an edit there returns [`EditError::LoadingEnd`].
    /// Both set this mark. The owner then waits for the load and runs the
    /// command again. A copy of the buffer starts without the mark.
    #[must_use]
    pub fn reached_load_end(&self) -> bool {
        self.load_end.is_set()
    }

    /// Returns the paged storage for a read of the lines up to `last`.
    ///
    /// Returns `None` for a whole file. The read fails on the last line of a
    /// running load.
    pub(super) fn paged_lines(&self, last: LineIndex) -> Option<TextRead<&PagedText>> {
        let paged = self.paged.as_deref()?;
        if paged.is_loading() && last.get() + 1 >= paged.line_count() {
            self.load_end.set();
            return Some(Err(NotResident));
        }
        Some(Ok(paged))
    }

    fn paged_edit<T>(&self, result: TextRead<Result<T, PagedEditError>>) -> Result<T, EditError> {
        match result {
            Err(NotResident) => Err(EditError::NotResident),
            Ok(Err(error)) => {
                if error == PagedEditError::LoadingEnd {
                    self.load_end.set();
                }
                Err(error.into())
            }
            Ok(Ok(value)) => Ok(value),
        }
    }

    pub(super) fn apply_paged(
        &mut self,
        transaction: &EditTransaction,
    ) -> Result<BufferVersion, EditError> {
        let result = self
            .paged
            .as_mut()
            .expect("the caller checked the storage")
            .apply(transaction);
        self.paged_edit(result)
    }

    pub(super) fn apply_step_paged(
        &mut self,
        transaction: &EditTransaction,
        open: Option<UndoStepId>,
    ) -> Result<UndoStepId, EditError> {
        let result = self
            .paged
            .as_mut()
            .expect("the caller checked the storage")
            .apply_step(transaction, open);
        self.paged_edit(result)
    }

    pub(super) fn applied_paged(&self) -> Result<Option<EditTransaction>, TransactionError> {
        self.paged
            .as_ref()
            .expect("the caller checked the storage")
            .applied_transaction()
    }
}

#[cfg(test)]
#[path = "large_tests.rs"]
mod tests;
