//! The change list: the files with incoming changes or commit changes.
//!
//! An incoming file enters by its path alone, so a file that no buffer holds
//! needs no read. The list orders the incoming files newest first and the
//! files that Git reports as changed after them, in path order. The model is
//! pure. See `docs/changes.md`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kvim_editor::Cursor;
use kvim_ui::WindowId;
use kvim_workspace::GitStatus;

/// The files with incoming changes, each with the time of its newest change.
///
/// The list holds one entry for each file of the workspace at most, so its
/// owner bounds it (D-022).
#[derive(Debug, Default)]
pub(crate) struct ChangeList {
    /// The newest change of each file, as a value of `clock`.
    incoming: BTreeMap<PathBuf, u64>,
    /// The incoming files that a burst of the watcher showed created.
    ///
    /// Each one is a key of `incoming`, so that map bounds the set.
    created: BTreeSet<PathBuf>,
    /// The count of changes that the list recorded.
    clock: u64,
    /// The step into another file that the last `]c` or `[c` named.
    armed: Option<ArmedStep>,
}

/// The step into another file that one `]c` or `[c` named.
///
/// A second key with the same direction at the same place takes the step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArmedStep {
    /// The window that held the focus.
    pub(crate) window: WindowId,
    /// The cursor of that window.
    pub(crate) cursor: Cursor,
    /// The file that the step opens.
    pub(crate) path: PathBuf,
    /// Whether the key stepped forward.
    pub(crate) forward: bool,
}

/// One file of the change list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ListedFile {
    /// The absolute path of the file.
    pub(crate) path: PathBuf,
    /// Whether the file holds an incoming change.
    pub(crate) incoming: bool,
}

impl ChangeList {
    /// Records an incoming change of one file, as its newest change.
    pub(crate) fn note(&mut self, path: PathBuf) {
        self.clock = self.clock.saturating_add(1);
        self.incoming.insert(path, self.clock);
    }

    /// Records an incoming file that a burst showed created, as its newest
    /// change.
    pub(crate) fn note_created(&mut self, path: PathBuf) {
        self.created.insert(path.clone());
        self.note(path);
    }

    /// Ends the incoming entry of one file that a burst showed gone, when a
    /// burst created it.
    ///
    /// Such a file is the temporary file of an atomic write, such as the one
    /// of `sed -i`, that a later burst renamed away. A file that existed
    /// before keeps its entry.
    pub(crate) fn forget_passed(&mut self, path: &Path) {
        if self.created.remove(path) {
            self.incoming.remove(path);
        }
    }

    /// Ends the incoming entry of one file, because no change of it waits.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.incoming.remove(path);
        self.created.remove(path);
    }

    /// Names the step into another file that a second key takes.
    pub(crate) fn arm(&mut self, step: ArmedStep) {
        self.armed = Some(step);
    }

    /// Takes the step that the last key named, so a step arms once.
    pub(crate) fn take_armed(&mut self) -> Option<ArmedStep> {
        self.armed.take()
    }

    /// Returns the files with incoming changes, in path order.
    pub(crate) fn incoming_paths(&self) -> impl Iterator<Item = &Path> {
        self.incoming.keys().map(PathBuf::as_path)
    }

    /// Returns every listed file: the incoming files newest first, then each
    /// file of `committed` that holds no incoming change, in its own order.
    pub(crate) fn files(&self, committed: &[(PathBuf, GitStatus)]) -> Vec<ListedFile> {
        let mut incoming: Vec<(&PathBuf, u64)> = self
            .incoming
            .iter()
            .map(|(path, order)| (path, *order))
            .collect();
        incoming.sort_by_key(|(_, order)| Reverse(*order));
        let mut files: Vec<ListedFile> = incoming
            .into_iter()
            .map(|(path, _)| ListedFile {
                path: path.clone(),
                incoming: true,
            })
            .collect();
        files.extend(
            committed
                .iter()
                .filter(|(path, _)| !self.incoming.contains_key(path))
                .map(|(path, _)| ListedFile {
                    path: path.clone(),
                    incoming: false,
                }),
        );
        files
    }
}

/// Returns the file after or before `current` in `files`.
///
/// A current file outside the list steps to the first file forward and to
/// the last file backward. No step wraps.
pub(crate) fn neighbor<'a>(
    files: &'a [ListedFile],
    current: Option<&Path>,
    forward: bool,
) -> Option<&'a ListedFile> {
    let at = current.and_then(|current| files.iter().position(|file| file.path == current));
    match (at, forward) {
        (Some(at), true) => files.get(at.checked_add(1)?),
        (Some(at), false) => files.get(at.checked_sub(1)?),
        (None, true) => files.first(),
        (None, false) => files.last(),
    }
}

#[cfg(test)]
#[path = "change_list_tests.rs"]
mod tests;
