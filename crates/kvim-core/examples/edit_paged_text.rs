//! Loads a large text page by page, edits it, and reads far text on a snapshot.
//!
//! This is the workflow of the paged storage of `kvim-core`. The owner scans
//! each page into a [`PageIndex`], and [`PagedText`] reads page text through a
//! [`PageSource`]. The source of the event loop holds only some pages, so a
//! far read returns [`NotResident`]. The same read then runs on a snapshot
//! whose source holds every page. [`TextBuffer::paged`] puts the text behind
//! the buffer interface. The crate does no input or output, so
//! [`MemoryPages`] stands for the file.
//!
//! Run it with `cargo run -p kvim-core --example edit_paged_text`.

use std::error::Error;
use std::sync::Arc;

use kvim_core::{
    EditError, EditTransaction, LineEnding, MemoryPages, NotResident, PAGE_BYTES, PageIndex,
    PageNumber, PageSource, PagedText, TextBuffer, TextChange, TextRead,
};

/// The source of the event loop: it holds the first page only.
#[derive(Debug)]
struct FirstPage(MemoryPages);

impl PageSource for FirstPage {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        if page.get() == 0 {
            self.0.page(page)
        } else {
            Err(NotResident)
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let file = "a line of the log\n".repeat(PAGE_BYTES / 6);
    let pages = MemoryPages::new(file.as_bytes());
    let summaries = pages.summaries();

    // The first page shows at once. The index job appends the other pages.
    let mut index = PageIndex::new();
    index.extend(PageNumber::new(0), [summaries[0]])?;
    let resident = Arc::new(FirstPage(pages.clone()));
    let mut text = PagedText::new(index, resident, LineEnding::Lf);
    println!("loaded {} of {} bytes", text.len_bytes(), file.len());

    // An edit in the loaded part does not stop the load.
    let start = text.char_position(0)?;
    text.apply(&EditTransaction::single(
        start,
        TextChange::insert(start, "# header\n"),
    ))??;
    text.extend_index(PageNumber::new(1), summaries[1..].iter().copied())?;
    text.finish_load();
    assert_eq!(text.len_bytes(), file.len() + "# header\n".len());

    // The last line lies on a page that the loop does not hold.
    let last = text.line_index(text.line_count() - 1)?;
    assert_eq!(text.line_text(last), Err(NotResident));
    let snapshot = text.snapshot(Arc::new(pages.clone()));
    assert_eq!(snapshot.line_text(last)?, "a line of the log");
    println!("line {}: {}", last.get() + 1, snapshot.line_text(last)?);

    // One undo is one pointer to the tree in front of the edit.
    assert_eq!(text.undo(), Some(start));
    assert_eq!(text.len_bytes(), file.len());

    // Behind the buffer interface, a large file reads and edits as a whole
    // file does. A far edit runs on a copy whose source holds every page, and
    // the copy keeps the undo history.
    let buffer = TextBuffer::paged(text);
    assert!(buffer.is_large());
    let end = buffer.char_position(buffer.len_chars())?;
    let append = EditTransaction::single(end, TextChange::insert(end, "the end\n"));
    assert_eq!(
        buffer.clone().apply(append.clone()),
        Err(EditError::NotResident)
    );
    let mut worker = buffer.with_page_source(Arc::new(pages));
    worker.apply(append)?;
    assert_eq!(worker.line_count(), buffer.line_count() + 1);
    assert_eq!(worker.undo(), Some(end));
    assert!(!worker.is_modified());
    Ok(())
}
