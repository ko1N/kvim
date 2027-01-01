//! The files of one paged text.
//!
//! A save of a large buffer writes a new file, and the text then reads that
//! file. An older undo step still names bytes of the file in front of the
//! save. So the text keeps the page index and the page source of each file
//! that a state of its history names (`docs/large-files.md`, Saving).
//!
//! Each text state names the bytes of one file: a state that an edit makes
//! takes the file of the state in front of it. So an undo or a redo across a
//! save changes the file that the text reads, and no piece names its file.

use std::collections::BTreeSet;
use std::mem;
use std::sync::Arc;

use super::page_index::PageIndex;
use super::page_lines::LineTables;
use super::paged::{PagedText, State};
use super::piece::PageSource;

/// The page index and the page source of one file that the text does not
/// read at this moment.
#[derive(Clone, Debug)]
pub(super) struct FileSide {
    pub(super) index: PageIndex,
    pub(super) source: Arc<dyn PageSource>,
    pub(super) loading: bool,
    lines: Arc<LineTables>,
}

impl PagedText {
    /// Returns the number of the file that the present text reads.
    ///
    /// The opened file has the number 0. Each save that replaced the file
    /// adds one. An undo across a save returns to the number in front of it.
    #[must_use]
    pub const fn file_number(&self) -> u32 {
        self.file
    }

    /// Returns the numbers of the files that the text and its undo history
    /// name. The owner keeps each of these files open.
    #[must_use]
    pub fn file_numbers(&self) -> BTreeSet<u32> {
        self.edits.files().chain([self.file]).collect()
    }

    /// Reports whether a growth of the file continues the present text.
    ///
    /// It does not behind an edit at the end of a file without a final line
    /// ending: the text then holds the line ending that the load added.
    #[must_use]
    pub const fn follows_growth(&self) -> bool {
        self.state.open
    }

    /// Returns the page index of one file, or `None` for a file that no state
    /// names.
    #[must_use]
    pub fn file_index(&self, file: u32) -> Option<&PageIndex> {
        if file == self.file {
            Some(&self.index)
        } else {
            self.others.get(&file).map(|side| &side.index)
        }
    }

    /// Makes the text read the file that a save wrote.
    ///
    /// `index` is the page index of the new file, and `source` reads its
    /// pages. The text stays equal, and it is then one piece over the new
    /// file and the saved state. The undo history stays: its steps read the
    /// older files. Returns the number of the new file.
    ///
    /// The load of the present file must be complete.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use kvim_core::{EditTransaction, LineEnding, MemoryPages, PagedText, TextChange};
    ///
    /// let pages = MemoryPages::new(b"one\n");
    /// let mut text = PagedText::new(pages.index(), Arc::new(pages), LineEnding::Lf);
    /// text.finish_load();
    /// let at = text.char_position(4).expect("the position exists");
    /// text.apply(&EditTransaction::single(at, TextChange::insert(at, "two\n")))
    ///     .expect("the pages are resident")
    ///     .expect("the position fits the text");
    ///
    /// // The save wrote the pieces to a new file.
    /// let saved = MemoryPages::new(b"one\ntwo\n");
    /// assert_eq!(text.replace_file(saved.index(), Arc::new(saved)), 1);
    /// assert!(!text.is_modified());
    /// assert_eq!(text.pieces().len(), 1);
    ///
    /// // The step in front of the save reads the old file.
    /// assert!(text.undo().is_some());
    /// assert_eq!(text.text().as_deref(), Ok("one\n"));
    /// assert_eq!(text.file_number(), 0);
    /// assert!(text.redo().is_some());
    /// assert_eq!(text.file_number(), 1);
    /// ```
    pub fn replace_file(&mut self, index: PageIndex, source: Arc<dyn PageSource>) -> u32 {
        debug_assert!(!self.loading, "a save writes a complete load only");
        let number = self.newest + 1;
        let side = FileSide {
            index: mem::replace(&mut self.index, index),
            source: mem::replace(&mut self.source, source),
            loading: mem::replace(&mut self.loading, false),
            lines: mem::take(&mut self.lines),
        };
        self.others.insert(self.file, side);
        self.file = number;
        self.newest = number;
        self.state = State {
            body: None,
            tail_start: 0,
            tail_chars_before: 0,
            tail_breaks_before: 0,
            break_before_tail: false,
            open: true,
            no_line: self.state.no_line,
            file: number,
        };
        self.edits.close_step();
        self.edits.replace_state(&self.state);
        self.edits.mark_saved();
        self.version += 1;
        self.release_files();
        number
    }

    /// Drops the undo history and each file that only it named.
    ///
    /// A save that wrote into the old file itself calls it: the bytes that
    /// the older steps name are gone.
    pub fn forget_history(&mut self) {
        self.edits.clear();
        self.release_files();
    }

    /// Replaces the page source of each file that `source` knows.
    ///
    /// A worker runs a command over the text with sources that wait for each
    /// page, also for a file that an undo of that command reaches.
    pub fn set_file_sources(&mut self, source: impl Fn(u32) -> Option<Arc<dyn PageSource>>) {
        if let Some(source) = source(self.file) {
            self.source = source;
        }
        for (file, side) in &mut self.others {
            if let Some(source) = source(*file) {
                side.source = source;
            }
        }
    }

    /// Makes the index and the source of the file of the present state the
    /// ones that the text reads. An undo and a redo call it.
    pub(super) fn enter_file(&mut self) {
        let Some(entered) = self.others.remove(&self.state.file) else {
            debug_assert_eq!(self.file, self.state.file, "the text keeps each named file");
            return;
        };
        let side = FileSide {
            index: mem::replace(&mut self.index, entered.index),
            source: mem::replace(&mut self.source, entered.source),
            loading: mem::replace(&mut self.loading, entered.loading),
            lines: mem::replace(&mut self.lines, entered.lines),
        };
        self.others.insert(self.file, side);
        self.file = self.state.file;
    }

    /// Drops the side of each file that no state names any longer.
    pub(super) fn release_files(&mut self) {
        if self.others.is_empty() {
            return;
        }
        let named = self.file_numbers();
        self.others.retain(|file, _| named.contains(file));
    }
}

#[cfg(test)]
#[path = "paged_files_tests.rs"]
mod tests;
