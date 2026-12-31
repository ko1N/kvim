//! The changes of the file tree, which are file operations of the session.
//!
//! A create, delete, rename, copy, or move runs as the one file operation of the
//! editor (D-017). It therefore waits for every earlier save and open, and each
//! later one waits for it, also for an unrelated path: a rule about paths would
//! need the filesystem, which the event loop never reads. Input waits from the
//! request on. A change that runs cannot be taken back, so `Ctrl-C` only drops
//! what follows it (D-023). See `docs/files.md`.

use std::path::Path;

use kvim_workspace::{FileOperation, TransferMode};

/// What one tree change does, as its messages name it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ChangeKind {
    Create,
    Delete,
    Rename,
    Copy,
    Move,
}

impl ChangeKind {
    /// Returns the kind and the first entry of one operation.
    pub(super) fn of(operation: &FileOperation) -> (Self, &Path) {
        let (kind, path) = match operation {
            FileOperation::Create { path, .. } => (Self::Create, Some(path)),
            FileOperation::Delete { paths } => (Self::Delete, paths.first()),
            FileOperation::Rename { from, .. } => (Self::Rename, Some(from)),
            FileOperation::Transfer { mode, sources, .. } => {
                let kind = match mode {
                    TransferMode::Copy => Self::Copy,
                    TransferMode::Move => Self::Move,
                };
                (kind, sources.first())
            }
        };
        (kind, path.map_or(Path::new(""), |path| path.as_path()))
    }

    pub(super) const fn progressive(self) -> &'static str {
        match self {
            Self::Create => "creating",
            Self::Delete => "deleting",
            Self::Rename => "renaming",
            Self::Copy => "copying",
            Self::Move => "moving",
        }
    }

    pub(super) const fn participle(self) -> &'static str {
        match self {
            Self::Create => "created",
            Self::Delete => "deleted",
            Self::Rename => "renamed",
            Self::Copy => "copied",
            Self::Move => "moved",
        }
    }
}

#[cfg(test)]
#[path = "tree_change_tests.rs"]
mod tests;
