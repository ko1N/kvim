//! The visible part of the lines of the paged storage.
//!
//! A frame reads only what it draws, so a line of many GiB costs a window the
//! pages of its start, its visible columns, and its end (`docs/large-files.md`).

use std::ops::Range;

use super::coordinates::LineIndex;
use super::paged::PagedText;
use super::residency::{LONG_LINE_CHARS, PAGE_BYTES, TextRead, VisibleText};

impl PagedText {
    /// Reads the pages that a window of `visible` pins.
    ///
    /// These are the pages of each short line, and of the start, the visible
    /// columns, and the end of each long line, each with one page on each
    /// side. A page source that records its reads then holds each page that
    /// the window reads. See [`LONG_LINE_CHARS`].
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the source cannot
    /// return a page.
    pub fn read_around(&self, visible: &VisibleText) -> TextRead<()> {
        let count = self.line_count();
        let first = visible.lines.start.min(count);
        let end = visible.lines.end.clamp(first, count);
        let total = self.total();
        let page = PAGE_BYTES as u64;
        let mut ranges: Vec<Range<u64>> = Vec::new();
        let mut push = |range: Range<u64>| {
            let range = range.start.saturating_sub(page)..(range.end + page).min(total.bytes);
            match ranges.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => ranges.push(range),
            }
        };
        for line in first..end {
            let start = self.prefix_at_line(line)?;
            let next = if (line as u64) < total.breaks {
                self.prefix_at_line(line + 1)?
            } else {
                total
            };
            if next.chars - start.chars <= LONG_LINE_CHARS as u64 + 2 {
                push(start.bytes..next.bytes);
                continue;
            }
            let shown_start = (start.chars + visible.columns.start as u64).min(next.chars);
            let shown_end = (start.chars + visible.columns.end as u64).min(next.chars);
            push(start.bytes..start.bytes);
            let from = self.prefix_at_char(shown_start as usize)?.bytes;
            let to = self.prefix_at_char(shown_end as usize)?.bytes;
            push(from..to);
            push(next.bytes..next.bytes);
        }
        for range in ranges {
            self.read(range)?;
        }
        Ok(())
    }

    /// Returns the characters of `columns` of one line, without its
    /// terminator.
    ///
    /// The read needs the pages of the line start and of the columns, and no
    /// other page of the line.
    ///
    /// # Errors
    ///
    /// Returns [`NotResident`](crate::NotResident) when the read needs a page
    /// that the source does not hold.
    pub fn line_part(&self, line: LineIndex, columns: Range<usize>) -> TextRead<String> {
        let start = self.prefix_at_line(line.get())?;
        let total = self.total();
        let from = (start.chars + columns.start as u64).min(total.chars);
        let to = (start.chars + columns.end as u64).clamp(from, total.chars);
        let from = self.prefix_at_char(from as usize)?;
        if from.breaks > start.breaks {
            // The first column lies behind the end of the line.
            return Ok(String::new());
        }
        let to = self.prefix_at_char(to as usize)?;
        let mut text = self.read_text(from.bytes..to.bytes)?;
        if let Some(end) = text.find('\n') {
            text.truncate(end);
            if text.ends_with('\r') {
                text.pop();
            }
        } else if text.ends_with('\r') && to.bytes < total.bytes {
            // A carriage return in front of a line feed belongs to the
            // terminator.
            if self.read(to.bytes..to.bytes + 1)? == b"\n" {
                text.pop();
            }
        }
        Ok(text)
    }
}

#[cfg(test)]
#[path = "paged_view_tests.rs"]
mod tests;
