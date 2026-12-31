//! The change list: the files with incoming changes or commit changes.
//!
//! An incoming file enters by its path alone, so a file that no buffer holds
//! needs no read. The list orders the incoming files newest first and the
//! files that Git reports as changed after them, in path order. The model is
//! pure. See `docs/changes.md`.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kvim_workspace::GitStatus;

/// The files with incoming changes, each with the time of its newest change.
///
/// The list holds one entry for each file of the workspace at most, so its
/// owner bounds it (D-022).
#[derive(Debug, Default)]
pub(crate) struct ChangeList {
    /// The newest change of each file, as a value of `clock`.
    incoming: BTreeMap<PathBuf, u64>,
    /// The count of changes that the list recorded.
    clock: u64,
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

    /// Ends the incoming entry of one file, because no change of it waits.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.incoming.remove(path);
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

#[cfg(test)]
#[path = "change_list_tests.rs"]
mod tests;
