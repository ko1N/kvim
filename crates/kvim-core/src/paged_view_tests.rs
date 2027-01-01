use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use super::*;
use crate::{LineEnding, MemoryPages, PageNumber, PageSource, TextBuffer};

/// A source that records the number of each page that it returns.
#[derive(Debug)]
struct Recording {
    pages: MemoryPages,
    read: Mutex<BTreeSet<u64>>,
}

impl PageSource for Recording {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        self.read
            .lock()
            .expect("no test thread panics with the lock")
            .insert(page.get());
        self.pages.page(page)
    }
}

fn recorded(text: &str) -> (PagedText, Arc<Recording>) {
    let pages = MemoryPages::new(text.as_bytes());
    let source = Arc::new(Recording {
        pages: pages.clone(),
        read: Mutex::new(BTreeSet::new()),
    });
    let mut paged = PagedText::new(
        pages.index(),
        Arc::clone(&source) as _,
        LineEnding::detect(text),
    );
    paged.finish_load();
    source.read.lock().expect("no panic").clear();
    (paged, source)
}

fn taken(source: &Recording) -> BTreeSet<u64> {
    std::mem::take(&mut *source.read.lock().expect("no panic"))
}

/// A line of 64 pages of two-byte characters, between two short lines.
fn long_line_text() -> String {
    format!("head\n{}\r\ntail\n", "\u{e9}".repeat(32 * PAGE_BYTES))
}

#[test]
fn a_part_of_a_long_line_reads_the_pages_of_its_columns_only() {
    let text = long_line_text();
    let (paged, source) = recorded(&text);
    let rope = TextBuffer::from_text(&text);
    let line = LineIndex::from_validated(1);

    let middle = 16 * PAGE_BYTES;
    let part = paged.line_part(line, middle..middle + 80);
    assert_eq!(part, rope.line_part(line, middle..middle + 80));
    assert_eq!(part.map(|part| part.chars().count()), Ok(80));
    let read = taken(&source);
    assert!(read.len() <= 3, "{read:?}");
    assert!(
        !read.contains(&64),
        "the read of the part needs no line end"
    );

    // The end of the line keeps no part of its terminator, and a column
    // behind the end reads nothing.
    let len = 32 * PAGE_BYTES;
    assert_eq!(
        paged.line_part(line, len - 2..len + 5).as_deref(),
        Ok("\u{e9}\u{e9}")
    );
    assert_eq!(paged.line_part(line, len..len + 5).as_deref(), Ok(""));
    assert_eq!(paged.line_part(line, len + 1..len + 5).as_deref(), Ok(""));
    let last = LineIndex::from_validated(2);
    assert_eq!(paged.line_part(last, 1..100).as_deref(), Ok("ail"));
}

#[test]
fn the_pages_of_a_window_hold_short_lines_and_the_shown_part_of_a_long_line() {
    let text = long_line_text();
    let (paged, source) = recorded(&text);
    let middle = 16 * PAGE_BYTES;
    let visible = VisibleText {
        lines: 0..3,
        columns: middle..middle + 80,
    };

    assert_eq!(paged.read_around(&visible), Ok(()));
    let read = taken(&source);
    // Each of the start, the shown part, and the end costs its page and one
    // page on each side, so the count does not grow with the line.
    assert!(read.len() <= 10, "{read:?}");
    assert!(!read.contains(&8), "{read:?}");

    // The pinned pages answer each read of the frame.
    let line = LineIndex::from_validated(1);
    let pinned = MemoryPages::new(text.as_bytes());
    let only: Vec<(u64, Arc<[u8]>)> = read
        .iter()
        .map(|page| {
            (
                *page,
                pinned
                    .page(PageNumber::new(*page))
                    .expect("the page exists"),
            )
        })
        .collect();
    let mut resident = paged.clone();
    resident.set_page_source(Arc::new(Only(only)));
    assert_eq!(resident.line_len_chars(line), Ok(32 * PAGE_BYTES));
    assert_eq!(
        resident
            .line_part(line, middle..middle + 80)
            .map(|part| part.len()),
        Ok(160)
    );
    assert_eq!(
        resident.line_text(LineIndex::from_validated(2)).as_deref(),
        Ok("tail")
    );
}

/// A source that holds the listed pages alone.
#[derive(Debug)]
struct Only(Vec<(u64, Arc<[u8]>)>);

impl PageSource for Only {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        self.0
            .iter()
            .find(|(number, _)| *number == page.get())
            .map(|(_, bytes)| Arc::clone(bytes))
            .ok_or(crate::NotResident)
    }
}
