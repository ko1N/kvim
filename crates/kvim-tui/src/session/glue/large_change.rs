//! The `impl Session` part of the outside change of a large file.
//!
//! A check of a large buffer reads no text. A file that only grew continues
//! its index pass, and the new lines are an incoming change. Every other
//! change follows the table of `docs/large-files.md` (Outside Changes).

use std::num::NonZeroU32;

use kvim_core::{LineHunk, LineSpan, PageNumber};
use kvim_input::Command;
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, ExternalChange, FileBuffer, FileIdentity, IndexChunk, IndexOutcome, LargeCheck,
    PageWant, ReloadTrigger,
};

use crate::session::Session;
use crate::session::file_ops::reload::ReloadOrigin;
use crate::session::large_file::LoadState;
use crate::session::messages::MessageLevel;
use crate::session::types::Redraw;

impl Session {
    /// Returns what a reload check does with the file of one large buffer, or
    /// `None` for a buffer that no check follows at this moment.
    ///
    /// A running load reads a growth itself, and a load that ended early
    /// keeps its part as it is.
    pub(super) fn large_reload_trigger(
        &self,
        buffer: BufferId,
        file: &FileBuffer,
    ) -> Option<ReloadTrigger> {
        let paged = file.text().paged_text()?;
        if self.large.load(buffer) != Some(LoadState::Complete) || paged.is_loading() {
            return None;
        }
        let recorded = file.identity();
        // A text that reads an older file, as behind an undo across a save,
        // holds unsaved changes. Only a comparison of the path answers for it.
        let Some(open) = self.large.disk_file(buffer, paged.file_number()) else {
            return Some(ReloadTrigger::Compare(recorded));
        };
        let index = paged.index();
        let last = index
            .page_count()
            .checked_sub(1)
            .and_then(|last| PageWant::of(index, PageNumber::new(last)));
        Some(ReloadTrigger::Large(LargeCheck {
            recorded,
            file: open,
            last,
            modified: file.is_modified(),
        }))
    }

    /// Starts the load of the part that the file of one large buffer grew by.
    ///
    /// The growth touches no piece of the text, so the unsaved changes stay.
    pub(super) fn follow_large_growth(
        &mut self,
        buffer: BufferId,
        identity: FileIdentity,
        origin: ReloadOrigin,
    ) -> Redraw {
        let Some(file) = self.buffers.get_mut(buffer) else {
            debug_assert!(false, "the publication gate found the buffer");
            return Redraw::Skipped;
        };
        let Some(paged) = file.text().paged_text() else {
            return Redraw::Skipped;
        };
        if !paged.follows_growth() {
            // The text ends with a line ending that the file does not hold.
            return self.report_external(buffer, ExternalChange::Changed, origin);
        }
        let index = paged.index();
        // A last line without its line ending continues, so it changes.
        let line = paged.line_count() - usize::from(!index.ends_with_line_break());
        let read = index.len_bytes().get();
        file.follow_growth(identity);
        self.large
            .start_growth(buffer, line, read, identity.len_bytes);
        Redraw::Needed
    }

    /// Records the lines of a growth whose load ended as an incoming change.
    /// Follow mode jumps to them.
    pub(super) fn finish_large_growth(&mut self, buffer: BufferId, chunk: &IndexChunk) {
        let Some(first) = self.large.take_growth(buffer) else {
            return;
        };
        let report = self.take_report(buffer);
        let Some(file) = self.buffers.get_mut(buffer) else {
            return;
        };
        if let Some(IndexOutcome::Complete { identity }) = chunk.end.map(|end| end.outcome) {
            // The pass read the file to its end, also behind a second growth.
            file.follow_growth(identity);
        }
        let lines = file.text().line_count();
        let first = first.min(lines);
        if first == lines {
            return;
        }
        let before = file.text().snapshot();
        let hunk = LineHunk {
            old: LineSpan::new(first, first),
            new: LineSpan::new(first, lines),
        };
        self.follow_change(buffer, first, true);
        self.record_incoming(buffer, &[hunk], before, report.as_ref());
        let _ = self.advance_follow();
    }

    /// Moves the follow window to a line whose pages are not resident.
    ///
    /// The move runs as the command of a count and `G`, so a worker brings
    /// the pages of the new view. Only the focused window runs a command.
    pub(super) fn follow_far_line(
        &mut self,
        window: WindowId,
        buffer: BufferId,
        line: usize,
    ) -> Redraw {
        let large = |file: &FileBuffer| file.text().is_large();
        let count = u32::try_from(line + 1).ok().and_then(NonZeroU32::new);
        if window != self.windows.focused_window() || !self.buffers.get(buffer).is_some_and(large) {
            return self.out.not_resident();
        }
        self.apply_editing_command(Command::MoveLastLine, count, None)
    }

    /// Marks one large buffer whose file changed in place or became shorter.
    ///
    /// The pieces of the text name bytes that the file no longer holds for
    /// certain, so the buffer refuses each edit and each save. Its resident
    /// text stays.
    pub(super) fn distrust_large_file(&mut self, buffer: BufferId, origin: ReloadOrigin) -> Redraw {
        self.large.set_read_only(buffer);
        if self.mark_external(buffer, ExternalChange::Changed, origin) == Redraw::Skipped {
            return Redraw::Skipped;
        }
        let name = self
            .buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned());
        self.set_message(
            format!(
                "{name} changed in place on disk; the buffer is read-only, use :e! to read it again"
            ),
            MessageLevel::Warning,
        );
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "large_change_tests.rs"]
mod tests;
