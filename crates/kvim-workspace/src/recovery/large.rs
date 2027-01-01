//! The changes of a large file in its recovery record, and their replay.
//!
//! A record of a large file holds no text. Its log starts at the file, and each
//! entry names its start as a character position and carries its replaced and
//! its inserted text (D-046). A restore replays the entries over the buffer of
//! the present file. An entry whose replaced text is still there applies. Any
//! other entry becomes a conflict: its lines of the present file take the text
//! of the user, and the conflict names them, as a merge of follow mode does.
//! `docs/files.md` owns the format.

use kvim_core::{
    BufferRevision, CharRange, EditError, EditTransaction, LineSpan, MergeConflict, NotResident,
    PagedText, TextBuffer, TextChange, TextRead,
};

use super::Reader;
use super::log::LoggedChange;

/// One change of a large file, as its recovery record holds it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveredChange {
    revision: BufferRevision,
    start: usize,
    removed: String,
    inserted: String,
}

impl RecoveredChange {
    /// Creates a change that replaced `removed` at character `start` with
    /// `inserted`, and led to `revision`.
    #[must_use]
    pub const fn new(
        revision: BufferRevision,
        start: usize,
        removed: String,
        inserted: String,
    ) -> Self {
        Self {
            revision,
            start,
            removed,
            inserted,
        }
    }

    /// Returns the revision of the buffer after the change.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the character position of the change in the text before it.
    #[must_use]
    pub const fn start(&self) -> usize {
        self.start
    }

    /// Returns the text that the change replaced.
    #[must_use]
    pub fn removed(&self) -> &str {
        &self.removed
    }

    /// Returns the text that the change inserted.
    #[must_use]
    pub fn inserted(&self) -> &str {
        &self.inserted
    }

    pub(super) fn logged(&self) -> LoggedChange {
        LoggedChange {
            revision: self.revision,
            start: self.start,
            removed: self.removed.clone(),
            inserted: self.inserted.clone(),
        }
    }
}

/// The changes of a large record after its valid entries.
pub(super) struct Collected {
    pub(super) changes: Vec<RecoveredChange>,
    pub(super) revision: BufferRevision,
    /// The bytes of the record up to the end of the last valid entry.
    pub(super) valid_bytes: usize,
}

/// Reads the entries that follow the empty start text at `reader`. A torn or
/// damaged entry ends the log, and the entries in front of it stay.
pub(super) fn collect(revision: BufferRevision, reader: &mut Reader<'_>) -> Collected {
    let mut collected = Collected {
        changes: Vec::new(),
        revision,
        valid_bytes: reader.at,
    };
    while !reader.is_finished() {
        let Some(change) = LoggedChange::decode(reader) else {
            break;
        };
        collected.revision = change.revision;
        collected.valid_bytes = reader.at;
        collected.changes.push(RecoveredChange::new(
            change.revision,
            change.start,
            change.removed,
            change.inserted,
        ));
    }
    collected
}

/// Returns the change that leads from `old` to `new`, two states of one
/// large text, or `None` when both hold the same text.
///
/// `old` reads its pages through the source of `new`, because it can hold an
/// older part of the load. The walk over the pieces reads no page, and the
/// texts of the change are read once.
pub(super) fn change_between(
    old: &TextBuffer,
    new: &TextBuffer,
) -> TextRead<Option<RecoveredChange>> {
    let (Some(old), Some(new_paged)) = (old.paged_text(), new.paged_text()) else {
        return Err(NotResident);
    };
    let mut old = old.clone();
    old.adopt_load(new_paged);
    old.set_page_source(new_paged.page_source());
    let Some(range) = new_paged.changed_since(&old) else {
        return Ok(None);
    };
    let read = |text: &PagedText, chars: usize| -> TextRead<String> {
        let start = text.char_position(range.start).map_err(|_| NotResident)?;
        let end = text
            .char_position(range.start + chars)
            .map_err(|_| NotResident)?;
        text.range_text(CharRange::new(start, end).map_err(|_| NotResident)?)
    };
    let removed = read(&old, range.removed_chars)?;
    let inserted = read(new_paged, range.inserted_chars)?;
    // The pieces can differ where the text does not, as after a typed and a
    // deleted word. The common ends of both texts leave the change.
    let Some(smallest) = LoggedChange::between(&removed, &inserted, new.revision()) else {
        return Ok(None);
    };
    Ok(Some(RecoveredChange::new(
        new.revision(),
        range.start + removed[..smallest.start].chars().count(),
        smallest.removed,
        smallest.inserted,
    )))
}

/// What the replay of the changes of a large record did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LargeReplay {
    /// The changes that applied, as conflicts or not.
    pub applied: usize,
    /// The lines where the present file differed from the replaced text of a
    /// change. The buffer holds the text of the user there. The file spans name
    /// the lines of the text in front of that change.
    pub conflicts: Vec<MergeConflict>,
    /// Whether a change could not apply. The changes in front of it stay.
    pub stopped: bool,
}

/// Replays the changes of a large record over `text`, oldest first.
///
/// Each change applies as one transaction. A caller runs the replay on a
/// [`TextBuffer::draft`] and applies [`TextBuffer::applied_transaction`] to the
/// buffer as one undo step. A worker runs it, because it reads the pages of each change.
///
/// # Errors
///
/// Returns [`NotResident`] when the text cannot read a page.
///
/// # Examples
///
/// ```
/// use kvim_core::{BufferRevision, TextBuffer};
/// use kvim_workspace::{RecoveredChange, replay_large_changes};
///
/// let mut text = TextBuffer::from_text("one\ntwo\n");
/// let revision = BufferRevision::default();
/// let changes = [
///     RecoveredChange::new(revision, 4, "two".into(), "2".into()),
///     RecoveredChange::new(revision, 0, "six".into(), "1".into()),
/// ];
/// let replay = replay_large_changes(&mut text, &changes).expect("a rope is resident");
/// assert_eq!(text.to_string(), "1\n2\n");
/// // The first line did not hold the replaced text, so it is a conflict.
/// assert_eq!(replay.conflicts.len(), 1);
/// assert_eq!(replay.conflicts[0].buffer.start, 0);
/// ```
pub fn replay_large_changes(
    text: &mut TextBuffer,
    changes: &[RecoveredChange],
) -> TextRead<LargeReplay> {
    let mut replay = LargeReplay::default();
    for change in changes {
        match replay_one(text, change)? {
            Some(step) => {
                shift_conflicts(&mut replay.conflicts, &step);
                replay.conflicts.extend(step.conflict);
                replay.applied += 1;
            }
            None => {
                replay.stopped = true;
                break;
            }
        }
    }
    Ok(replay)
}

/// One applied change: its lines in front of it and the line count it added.
struct Step {
    /// The last line of the text in front of the change that it touched.
    last_line: usize,
    /// The line breaks that the change added, less the ones it removed.
    delta: isize,
    conflict: Option<MergeConflict>,
}

/// Applies one change, or returns `None` when no transaction can apply it.
fn replay_one(text: &mut TextBuffer, change: &RecoveredChange) -> TextRead<Option<Step>> {
    let len = text.len_chars();
    let removed_chars = change.removed.chars().count();
    let position = |at: usize| text.char_position(at).map_err(|_| NotResident);
    let matches = change.start + removed_chars <= len && {
        let range = CharRange::new(
            position(change.start)?,
            position(change.start + removed_chars)?,
        )
        .map_err(|_| NotResident)?;
        text.range_text(range)? == change.removed
    };
    let (start, end, inserted, conflict) = if matches {
        (
            change.start,
            change.start + removed_chars,
            change.inserted.clone(),
            false,
        )
    } else {
        // The final line ending stays, so each range ends in front of it.
        let last = len.saturating_sub(1);
        let start = change.start.min(last);
        let end = (change.start + removed_chars).min(last).max(start);
        let first_line = text.char_to_line(position(start)?)?;
        let last_line = text.char_to_line(position(end)?)?;
        let region_start = text.line_start(first_line)?.get();
        let region_end = match text.line_index(last_line.get() + 1) {
            Ok(next) if next.get() < text.line_count() => text.line_start(next)?.get(),
            _ => len,
        };
        let before = text.range_text(
            CharRange::new(position(region_start)?, position(start)?).map_err(|_| NotResident)?,
        )?;
        let after = text.range_text(
            CharRange::new(position(end)?, position(region_end)?).map_err(|_| NotResident)?,
        )?;
        (
            region_start,
            region_end,
            before + &change.inserted + &after,
            true,
        )
    };
    let first_line = text.char_to_line(position(start)?)?.get();
    let removed = text
        .range_text(CharRange::new(position(start)?, position(end)?).map_err(|_| NotResident)?)?;
    let removed_breaks = removed.matches('\n').count();
    let inserted_breaks = inserted.matches('\n').count();
    let at = position(start)?;
    let range = CharRange::new(at, position(end)?).map_err(|_| NotResident)?;
    match text.apply(EditTransaction::single(
        at,
        TextChange::replace(range, inserted),
    )) {
        Ok(_) => {}
        Err(EditError::NotResident) => return Err(NotResident),
        Err(_) => return Ok(None),
    }
    let conflict = conflict.then(|| MergeConflict {
        base: LineSpan::new(first_line, first_line + removed_breaks),
        buffer: LineSpan::new(first_line, first_line + inserted_breaks),
        file: LineSpan::new(first_line, first_line + removed_breaks),
    });
    Ok(Some(Step {
        last_line: first_line + removed_breaks,
        delta: inserted_breaks as isize - removed_breaks as isize,
        conflict,
    }))
}

/// Moves the buffer lines of the older conflicts over one later change.
fn shift_conflicts(conflicts: &mut [MergeConflict], step: &Step) {
    let moved = |line: usize| line.saturating_add_signed(step.delta);
    for conflict in conflicts {
        if step.last_line < conflict.buffer.start {
            conflict.buffer =
                LineSpan::new(moved(conflict.buffer.start), moved(conflict.buffer.end));
        } else if step.last_line < conflict.buffer.end.max(conflict.buffer.start + 1) {
            let end = moved(conflict.buffer.end).max(conflict.buffer.start);
            conflict.buffer = LineSpan::new(conflict.buffer.start, end);
        }
    }
}

#[cfg(test)]
#[path = "large_tests.rs"]
mod tests;
