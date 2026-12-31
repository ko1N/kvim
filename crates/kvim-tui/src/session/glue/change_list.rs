//! The `impl Session` part of the change list: the files with incoming or
//! commit changes, and the rows of `Space gc`.
//!
//! The list holds paths alone, so the loop reads no file to fill it. A file
//! that a buffer holds leaves the incoming part when the buffer holds no
//! incoming change any more. See `docs/changes.md`.

use std::path::{Path, PathBuf};

use kvim_language::DocumentPosition;
use kvim_path::WorktreeRelativePath;
use kvim_runtime::WatchBatch;
use kvim_workspace::{BufferId, Candidate, GitStatus};

use crate::change_list::{ArmedStep, ListedFile, neighbor};
use crate::language::PendingPosition;
use crate::session::Session;
use crate::session::messages::{MessageLevel, file_counts};
use crate::session::types::Redraw;

/// One file of the change list with the place of its first change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) struct ListedChange {
    /// The file and whether it holds an incoming change.
    pub(in crate::session) file: ListedFile,
    /// The zero-based line of its first change, or 0 when none is known.
    pub(in crate::session) line: usize,
    /// The source labels of its incoming changes, joined.
    pub(in crate::session) source: String,
    /// The Git state of the file, or `None` while Git reports none.
    pub(in crate::session) git: Option<GitStatus>,
}

impl Session {
    /// Records the one file that a host report names, as a burst of that file.
    pub(in crate::session) fn note_reported_file(&mut self, path: PathBuf) {
        self.follow_burst(Some(path.clone()));
        let listed = self.env.settings.changes.incoming_highlights;
        if listed && self.buffers.find_path(&path).is_none() {
            self.change_list.note(path);
        }
    }

    /// Records the changed files of one burst that no buffer holds.
    ///
    /// A loaded buffer enters the list when its check records an incoming
    /// change. The setting `changes.incoming_highlights` off records nothing.
    /// A file that an earlier burst created and this one shows gone leaves the
    /// list, so the temporary file of an atomic write neither stays listed
    /// nor counts for follow. The burst tells it, so the loop reads no file.
    ///
    /// Follow takes the last named file that the burst neither shows gone nor
    /// created without a buffer. A created file can be the temporary file of
    /// an atomic write, so follow opens it only after a later burst names it.
    pub(in crate::session) fn note_watched_files(&mut self, batch: &WatchBatch) {
        let files = batch.files();
        let created = batch.created_files();
        let left = batch.left_files();
        let followed = files
            .iter()
            .rev()
            .find(|path| {
                left.binary_search(path).is_err()
                    && (created.binary_search(path).is_err()
                        || self.buffers.find_path(path).is_some())
            })
            .cloned();
        self.follow_burst(followed);
        if self.env.settings.changes.incoming_highlights {
            for path in files {
                if self.buffers.find_path(&path).is_some() {
                    continue;
                }
                if created.binary_search(&path).is_ok() {
                    self.change_list.note_created(path);
                } else {
                    self.change_list.note(path);
                }
            }
        }
        // A file gone now still names its change above, so the end of the
        // entry of a created file comes after it.
        for path in batch.left_files() {
            self.change_list.forget_passed(&path);
        }
    }

    /// Records an incoming change of one loaded buffer as its newest change.
    pub(in crate::session) fn note_incoming_buffer(&mut self, buffer: BufferId) {
        if let Some(path) = self.buffers.get(buffer).and_then(|file| file.path()) {
            self.change_list.note(path.to_path_buf());
        }
    }

    /// Returns the change list: the incoming files newest first, then the
    /// files that Git reports as changed.
    ///
    /// A loaded file whose incoming changes the user saw leaves the incoming
    /// part, and stays as a commit change while Git names it.
    pub(in crate::session) fn listed_changes(&mut self) -> Vec<ListedChange> {
        let mut seen = Vec::new();
        let mut listed = Vec::new();
        for file in self.change_list.files(&self.sidebar.committed) {
            let buffer = self.buffers.find_path(&file.path);
            let (line, mut source) = self.first_change(buffer, file.incoming);
            if source.is_empty()
                && file.incoming
                && let Some(label) = self.source.reports.label(&file.path)
            {
                // A report waits for its check or names a file that no
                // buffer holds.
                label.clone_into(&mut source);
            }
            if file.incoming && buffer.is_some() && line.is_none() {
                seen.push(file.path);
                continue;
            }
            let git = self.committed_state(&file.path);
            listed.push(ListedChange {
                file,
                line: line.unwrap_or(0),
                source,
                git,
            });
        }
        if seen.is_empty() {
            return listed;
        }
        for path in &seen {
            self.change_list.forget(path);
        }
        // A file that left the incoming part can still be a commit change.
        self.listed_changes()
    }

    /// Returns one picker row for each file of the change list.
    pub(in crate::session) fn change_candidates(&mut self) -> Vec<Candidate> {
        let root = self.env.root.as_path().to_path_buf();
        self.listed_changes()
            .into_iter()
            .map(|change| {
                let relative = change
                    .file
                    .path
                    .strip_prefix(&root)
                    .ok()
                    .and_then(|relative| WorktreeRelativePath::new(relative).ok());
                Candidate::change(
                    &root,
                    change.file.path,
                    relative,
                    change.line,
                    change.git,
                    &change.source,
                )
            })
            .collect()
    }

    /// Returns the first line of the first change of one loaded buffer and the
    /// labels of its incoming changes.
    ///
    /// An incoming file names its first incoming range, and a commit file its
    /// first commit change. `None` names no known change.
    fn first_change(&self, buffer: Option<BufferId>, incoming: bool) -> (Option<usize>, String) {
        let Some((buffer, file)) = buffer.and_then(|id| Some((id, self.buffers.get(id)?))) else {
            return (None, String::new());
        };
        let text = file.text();
        if incoming {
            let ranges = self.incoming.ranges(buffer, text.revision().generation());
            let mut sources: Vec<&str> = Vec::new();
            for range in ranges {
                for source in range.sources() {
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                }
            }
            return (
                ranges.first().map(|range| range.first()),
                sources.join(", "),
            );
        }
        let line = self.commit.marks(buffer).and_then(|marks| {
            marks
                .changes(file_counts(text).0)
                .first()
                .map(|(first, _)| *first)
        });
        (line, String::new())
    }

    /// Names the next file of the change list after the last change of the
    /// buffer, or the previous file before its first change, and opens it at
    /// a second key.
    ///
    /// `note` names the end of the buffer. A second key with the same
    /// direction at the same place opens the named file at its first change,
    /// and the step records a jump, because it leaves the buffer. Without a
    /// further file the key reports `note` alone.
    pub(in crate::session) fn step_into_file(&mut self, forward: bool, note: &str) -> Redraw {
        let armed = self.change_list.take_armed();
        let current = self
            .buffers
            .get(self.active())
            .and_then(|file| file.path())
            .map(Path::to_path_buf);
        let listed = self.listed_changes();
        let files: Vec<ListedFile> = listed.iter().map(|change| change.file.clone()).collect();
        let Some(next) = neighbor(&files, current.as_deref(), forward) else {
            self.set_message(note, MessageLevel::Info);
            return Redraw::Needed;
        };
        let line = listed
            .iter()
            .find(|change| change.file.path == next.path)
            .map_or(0, |change| change.line);
        let step = ArmedStep {
            window: self.windows.focused_window(),
            cursor: self.cursor(),
            path: next.path.clone(),
            forward,
        };
        if armed.as_ref() == Some(&step) {
            self.record_jump();
            let position = DocumentPosition::new(u32::try_from(line).unwrap_or(u32::MAX), 0);
            return self
                .open_at(step.path, PendingPosition::Document(position))
                .or(Redraw::Needed);
        }
        let root = self.env.root.as_path();
        let name = step
            .path
            .strip_prefix(root)
            .unwrap_or(&step.path)
            .display()
            .to_string();
        let key = if forward { "]c" } else { "[c" };
        self.change_list.arm(step);
        self.set_message(format!("{note}; {key} opens {name}"), MessageLevel::Info);
        Redraw::Needed
    }

    /// Returns the Git state of one file from the newest applied status.
    fn committed_state(&self, path: &Path) -> Option<GitStatus> {
        self.sidebar
            .committed
            .binary_search_by(|(committed, _)| committed.as_path().cmp(path))
            .ok()
            .and_then(|at| self.sidebar.committed.get(at))
            .map(|(_, state)| *state)
    }
}

#[cfg(test)]
#[path = "change_list_tests.rs"]
mod tests;
