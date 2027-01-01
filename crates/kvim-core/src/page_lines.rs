//! The line table of a page: where each line break of the page ends.
//!
//! A read of a line must find a line break inside a page. A scan of the page
//! for each read would make a frame and a search cost the page size for each
//! line. The table costs one scan of the page. [`LineTables`] keeps the tables
//! of the pages that the last reads touched.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use super::page_index::{char_offset, count_chars, is_continuation};

/// The number of pages whose line tables one text keeps.
///
/// Anchor: structure. A read names two positions, the start and the end of a
/// line or a range, and each of them can lie on the border of two pages.
const LINE_TABLE_PAGES: usize = 4;

/// The end of each line break of one page.
#[derive(Debug)]
pub(super) struct LineTable {
    /// The bytes that the table describes. A page that was read again has
    /// other bytes, and its table is built again.
    page: Arc<[u8]>,
    /// For each line feed: the offset behind it, and the characters that start
    /// in the page in front of that offset.
    ends: Vec<(u32, u32)>,
}

/// One position of a page between two characters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PagePosition {
    /// The byte offset in the page.
    pub(super) at: usize,
    /// The characters that start in the page in front of the offset.
    pub(super) chars: u64,
    /// The line feeds of the page in front of the offset.
    pub(super) breaks: u64,
}

impl LineTable {
    fn build(page: &Arc<[u8]>, len: usize) -> Self {
        let mut ends = Vec::new();
        let mut chars = 0_u32;
        for (at, byte) in page[..len].iter().enumerate() {
            chars += u32::from(!is_continuation(*byte));
            if *byte == b'\n' {
                // A page holds 64 KiB, so each offset fits.
                ends.push((at as u32 + 1, chars));
            }
        }
        Self {
            page: Arc::clone(page),
            ends,
        }
    }

    /// Returns the position behind the line feed `number`, counted from one.
    pub(super) fn after_break(&self, number: u64) -> Option<PagePosition> {
        let (at, chars) = *self
            .ends
            .get(usize::try_from(number.checked_sub(1)?).ok()?)?;
        Some(PagePosition {
            at: at as usize,
            chars: u64::from(chars),
            breaks: number,
        })
    }

    /// Returns the position behind the last line feed for which `before`
    /// holds, or the start of the page.
    fn line_start(&self, before: impl Fn(&(u32, u32)) -> bool) -> PagePosition {
        let breaks = self.ends.partition_point(before);
        let (at, chars) = breaks.checked_sub(1).map_or((0, 0), |last| self.ends[last]);
        PagePosition {
            at: at as usize,
            chars: u64::from(chars),
            breaks: breaks as u64,
        }
    }

    /// Returns the position at which the character `number` of the page
    /// starts, counted from zero. It scans one line.
    pub(super) fn at_char(&self, bytes: &[u8], number: u64) -> Option<PagePosition> {
        let start = self.line_start(|(_, chars)| u64::from(*chars) <= number);
        let at = start.at + char_offset(&bytes[start.at..], number - start.chars)?;
        Some(PagePosition {
            at,
            chars: number,
            breaks: start.breaks,
        })
    }

    /// Returns the position of one byte offset of the page. It scans one line.
    pub(super) fn at_byte(&self, bytes: &[u8], at: usize) -> PagePosition {
        let start = self.line_start(|(end, _)| *end as usize <= at);
        PagePosition {
            at,
            chars: start.chars + count_chars(&bytes[start.at..at]),
            breaks: start.breaks,
        }
    }
}

/// The line tables of the pages that the last reads of one text touched.
///
/// The copies of one text share it. It holds derived data, so a lost table
/// costs one scan.
#[derive(Debug, Default)]
pub(super) struct LineTables(Mutex<VecDeque<(u64, Arc<LineTable>)>>);

impl LineTables {
    /// Returns the table of one page, and builds it on the first use.
    pub(super) fn table(&self, page: u64, bytes: &Arc<[u8]>, len: usize) -> Arc<LineTable> {
        let mut tables = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let found = tables
            .iter()
            .position(|(number, table)| *number == page && Arc::ptr_eq(&table.page, bytes));
        let table = match found.and_then(|found| tables.remove(found)) {
            Some((_, table)) => table,
            None => {
                tables.retain(|(number, _)| *number != page);
                tables.truncate(LINE_TABLE_PAGES - 1);
                Arc::new(LineTable::build(bytes, len))
            }
        };
        tables.push_front((page, Arc::clone(&table)));
        table
    }
}

#[cfg(test)]
#[path = "page_lines_tests.rs"]
mod tests;
