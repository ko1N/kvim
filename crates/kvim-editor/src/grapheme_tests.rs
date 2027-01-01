//! Unit tests for the cluster boundary helpers.

use super::*;

/// `e` and a combining acute, then `x`, then `a` and two combining marks.
const MARKED: &str = "e\u{301}xa\u{300}\u{308}\n";

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text)
}

fn first_line(buffer: &TextBuffer) -> LineIndex {
    buffer.line_index(0).expect("the first line exists")
}

#[test]
fn an_ascii_line_keeps_every_column() {
    let buffer = buffer("alpha\n");
    let line = first_line(&buffer);
    for column in 0..=5 {
        assert_eq!(snapped_column(&buffer, line, column).unwrap(), column);
    }
    assert_eq!(column_left(&buffer, line, 3, 2).unwrap(), 1);
    assert_eq!(column_right(&buffer, line, 3, 2).unwrap(), 5);
}

#[test]
fn a_column_inside_a_cluster_moves_to_the_cluster_start() {
    let buffer = buffer(MARKED);
    let line = first_line(&buffer);
    // The clusters start at 0, 2, and 3, and the line holds six characters.
    assert_eq!(snapped_column(&buffer, line, 0).unwrap(), 0);
    assert_eq!(snapped_column(&buffer, line, 1).unwrap(), 0);
    assert_eq!(snapped_column(&buffer, line, 2).unwrap(), 2);
    assert_eq!(snapped_column(&buffer, line, 3).unwrap(), 3);
    assert_eq!(snapped_column(&buffer, line, 4).unwrap(), 3);
    assert_eq!(snapped_column(&buffer, line, 5).unwrap(), 3);
    assert_eq!(snapped_column(&buffer, line, 6).unwrap(), 6);
}

#[test]
fn one_step_passes_one_whole_cluster() {
    let buffer = buffer(MARKED);
    let line = first_line(&buffer);
    assert_eq!(column_right(&buffer, line, 0, 1).unwrap(), 2);
    assert_eq!(column_right(&buffer, line, 2, 1).unwrap(), 3);
    assert_eq!(column_left(&buffer, line, 3, 1).unwrap(), 2);
    assert_eq!(column_left(&buffer, line, 2, 1).unwrap(), 0);
}

#[test]
fn a_step_stops_at_the_line_limits() {
    let buffer = buffer(MARKED);
    let line = first_line(&buffer);
    assert_eq!(column_left(&buffer, line, 3, 9).unwrap(), 0);
    assert_eq!(column_right(&buffer, line, 0, 9).unwrap(), 6);
}

#[test]
fn a_count_names_clusters_and_not_characters() {
    let buffer = buffer(MARKED);
    let line = first_line(&buffer);
    // Three clusters hold six characters, so a count of two reaches the third.
    assert_eq!(column_right(&buffer, line, 0, 2).unwrap(), 3);
    assert_eq!(column_left(&buffer, line, 3, 2).unwrap(), 0);
}

#[test]
fn a_step_left_stops_at_the_first_column_of_an_empty_line() {
    let buffer = buffer("\n");
    let line = first_line(&buffer);
    assert_eq!(snapped_column(&buffer, line, 0).unwrap(), 0);
    assert_eq!(column_left(&buffer, line, 0, 3).unwrap(), 0);
}

mod long_line {
    use std::collections::BTreeSet;
    use std::num::NonZeroU16;
    use std::sync::{Arc, Mutex};

    use kvim_core::{LineEnding, MemoryPages, PAGE_BYTES, PageNumber, PageSource, PagedText};
    use kvim_input::{Command, Mode};
    use kvim_settings::EditorSettings;

    use super::*;
    use crate::{
        EditContext, EditingState, Operator, PendingOperator, Registers, Viewport, WindowState,
    };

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
                .expect("no test thread panics")
                .insert(page.get());
            self.pages.page(page)
        }
    }

    /// A line of 64 pages: `e` with a combining acute, then `x`, again and again.
    fn marked_line() -> String {
        format!("head\n{}\ntail\n", "e\u{301}x".repeat(16 * PAGE_BYTES))
    }

    #[test]
    fn a_step_on_a_long_line_reads_the_characters_around_its_column() {
        let buffer = buffer(&marked_line());
        let line = buffer.line_index(1).expect("the line exists");
        let column = 30_000;
        // Column 30,000 holds an `e`, and its acute follows, so the acute
        // snaps to the `e`.
        assert_eq!(snapped_column(&buffer, line, column + 1), Ok(column));
        assert_eq!(column_right(&buffer, line, column, 1), Ok(column + 2));
        assert_eq!(column_right(&buffer, line, column, 2), Ok(column + 3));
        assert_eq!(column_left(&buffer, line, column + 2, 2), Ok(column - 1));
        assert_eq!(
            boundary_at_or_after(&buffer, line, column + 1),
            Ok(column + 2)
        );
    }

    #[test]
    fn motions_and_edits_on_a_line_of_many_pages_read_no_page_between_its_ends() {
        let text = marked_line();
        let pages = MemoryPages::new(text.as_bytes());
        let source = Arc::new(Recording {
            pages: pages.clone(),
            read: Mutex::new(BTreeSet::new()),
        });
        let mut paged = PagedText::new(pages.index(), Arc::clone(&source) as _, LineEnding::Lf);
        paged.finish_load();
        let mut buffer = TextBuffer::paged(paged);
        let rows = NonZeroU16::new(10).expect("ten is not zero");
        let cells = NonZeroU16::new(40).expect("forty is not zero");
        let mut view = WindowState::new(Viewport::new(rows, cells));
        let mut state = EditingState::new();
        let settings = EditorSettings::default();
        let mut registers = Registers::default();
        let middle = 24 * PAGE_BYTES;
        state
            .move_to(&buffer, &mut view, 1, middle)
            .expect("the pages are in memory");
        let mut context = EditContext {
            buffer: &mut buffer,
            settings: &settings,
            search: None,
            language_indent_width: None,
            registers: &mut registers,
        };
        for command in [Command::MoveRight, Command::MoveRight, Command::MoveLeft] {
            let _ = state
                .apply(&mut context, &mut view, command, None)
                .expect("in memory");
        }
        // `x` deletes the cluster under the cursor.
        let delete = PendingOperator {
            operator: Operator::Delete,
            count: None,
        };
        let _ = state
            .apply_operator(
                &mut context,
                &mut view,
                delete,
                Command::MoveRight,
                None,
                None,
            )
            .expect("in memory");
        state
            .enter_mode(context.buffer, &mut view, Mode::Insert)
            .expect("in memory");
        let _ = state
            .insert_text(&mut context, &mut view, "ab")
            .expect("in memory");
        let _ = state
            .delete_backward(&mut context, &mut view)
            .expect("in memory");
        let _ = state
            .apply(&mut context, &mut view, Command::ReturnToNormal, None)
            .expect("in memory");
        let _ = state
            .apply(&mut context, &mut view, Command::Undo, None)
            .expect("in memory");

        let read = std::mem::take(&mut *source.read.lock().expect("no panic"));
        // The line holds pages 0 to 64. Its middle part costs pages 23 to 25.
        let far: Vec<&u64> = read.iter().filter(|page| (3..20).contains(*page)).collect();
        assert!(far.is_empty(), "the commands read the pages {read:?}");
        assert_eq!(
            buffer.line_len_chars(buffer.line_index(1).expect("the line")),
            Ok(48 * PAGE_BYTES - 1)
        );
        assert_eq!(view.cursor().line().get(), 1);
    }
}
