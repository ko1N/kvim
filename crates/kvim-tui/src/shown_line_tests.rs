use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use ratatui::buffer::Buffer as CellBuffer;
use ratatui::layout::{Position, Rect};

use kvim_core::{LineEnding, MemoryPages, PAGE_BYTES, PageNumber, PageSource, PagedText};
use kvim_editor::{ColumnLimit, Cursor};
use kvim_settings::EditorSettings;

use super::super::buffer_view::{
    BracketHighlight, RegionFocus, WindowView, cursor_cell, render_window,
};
use super::super::cells::layout_row;
use super::super::theme::Theme;
use super::*;

/// A source that records the number of each page that it returns.
#[derive(Debug)]
struct Counting {
    pages: MemoryPages,
    reads: Mutex<BTreeSet<u64>>,
}

impl Counting {
    fn take(&self) -> BTreeSet<u64> {
        std::mem::take(&mut *self.reads.lock().expect("no test thread panics"))
    }
}

impl PageSource for Counting {
    fn page(&self, page: PageNumber) -> TextRead<Arc<[u8]>> {
        self.reads
            .lock()
            .expect("no test thread panics")
            .insert(page.get());
        self.pages.page(page)
    }
}

/// Returns a large buffer of `text` and the source that counts its reads.
fn counted(text: &str) -> (TextBuffer, Arc<Counting>) {
    let pages = MemoryPages::new(text.as_bytes());
    let source = Arc::new(Counting {
        pages: pages.clone(),
        reads: Mutex::new(BTreeSet::new()),
    });
    let mut paged = PagedText::new(pages.index(), Arc::clone(&source) as _, LineEnding::Lf);
    paged.finish_load();
    (TextBuffer::paged(paged), source)
}

/// A line of 64 pages: runs of the digits and one tab at each 1,000th
/// character.
fn long_line() -> String {
    let mut line = String::with_capacity(64 * PAGE_BYTES);
    while line.len() < 64 * PAGE_BYTES {
        line.push('\t');
        for digit in 0..999 {
            line.push(char::from(b'0' + (digit % 10) as u8));
        }
    }
    format!("head\n{line}\ntail\n")
}

fn line(buffer: &TextBuffer, index: usize) -> LineIndex {
    buffer.line_index(index).expect("the line exists")
}

#[test]
fn a_short_line_reads_completely_and_aligns_its_tabs_from_its_start() {
    let buffer = TextBuffer::from_text("a\tb\tc\n");
    let shown = ShownLine::read(&buffer, line(&buffer, 0), 2, 4).expect("the line is resident");
    assert_eq!(
        (shown.text.as_str(), shown.origin, shown.is_part()),
        ("a\tb\tc", 0, false)
    );
    let first_cell = terminal_column(&shown.text, 4, 2);
    assert_eq!(
        shown.layout(4, 2, 4),
        layout_row(&shown.text, 4, first_cell, 4)
    );
    assert_eq!(shown.cell_of(4, 2, 3), Some(1));
    assert_eq!(shown.cell_of(4, 2, 1), None);
}

#[test]
fn a_long_line_reads_its_visible_part_and_aligns_a_tab_from_the_first_visible_character() {
    let text = long_line();
    let buffer = TextBuffer::from_text(&text);
    let left = 30_000;
    let shown = ShownLine::read(&buffer, line(&buffer, 1), left, 8).expect("the line is resident");
    assert!(shown.is_part());
    assert_eq!((shown.text.as_str(), shown.origin), ("\t0123456", left));
    let row = shown.layout(4, left, 8);
    // The tab at the left edge takes a whole tab stop from that character.
    let columns: Vec<usize> = row.iter().map(|cell| cell.column).collect();
    assert_eq!(
        columns,
        [
            left,
            left,
            left,
            left,
            left + 1,
            left + 2,
            left + 3,
            left + 4
        ]
    );
    assert_eq!(shown.cell_of(4, left, left + 2), Some(5));
    assert_eq!(shown.cell_of(4, left, left + 9), Some(usize::MAX));
}

#[test]
fn a_window_draws_a_line_of_many_pages_from_the_pages_of_its_visible_part() {
    let text = long_line();
    let (buffer, source) = counted(&text);
    let left = 32 * PAGE_BYTES;
    let cursor = Cursor::clamped(&buffer.snapshot(), 1, left + 3, ColumnLimit::LastCharacter)
        .expect("the snapshot reads every page");
    let settings = EditorSettings::default();
    let view = WindowView {
        buffer: &buffer,
        name: "large.txt",
        path: None,
        external: None,
        root: Path::new("/workspace"),
        home: None,
        first_line: 0,
        left_column: left,
        cursor,
        selection: None,
        search: None,
        highlights: &[],
        diagnostics: &[],
        removed: &[],
        changes: &[],
        source_presentation: None,
        commit_marks: None,
        follow: None,
        focus: RegionFocus::Focused,
        brackets: BracketHighlight::Shown,
        display: &settings.display,
        tab_width: 4,
    };
    let area = Rect::new(0, 0, 40, 5);
    let _before = source.take();
    let mut target = CellBuffer::empty(area);
    render_window(&mut target, area, Theme::new(), &view).expect("every page is in memory");
    let position = cursor_cell(area, &view).expect("every page is in memory");
    // The line holds pages 0 to 64. The frame reads its start, its visible
    // part, and its end.
    let reads = source.take();
    assert!(reads.len() <= 4, "the frame read the pages {reads:?}");

    let expected: String = text
        .lines()
        .nth(1)
        .expect("the long line")
        .chars()
        .skip(left)
        .take(8)
        .collect();
    let row: String = (0..area.width)
        .filter_map(|x| target.cell((x, 2)).map(|cell| cell.symbol().to_owned()))
        .collect();
    assert!(row.contains(&expected), "{row:?} holds {expected:?}");
    let shown = ShownLine::read(&buffer, line(&buffer, 1), left, 40).expect("resident");
    let cells = shown
        .cell_of(4, left, left + 3)
        .expect("the cursor is visible");
    assert_eq!(position.map(|position| position.y), Some(2));
    assert!(position.is_some_and(|position: Position| usize::from(position.x) >= cells));
}
