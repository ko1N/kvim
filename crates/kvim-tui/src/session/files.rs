//! How far the file commands reach, and what a file outside the root gets.
//!
//! The session turns every path that the user names into one [`FilePath`] here,
//! and the file worker resolves it. A file outside the root starts no language
//! server and joins no server session. See `docs/files.md`.

use std::path::{Component, Path, PathBuf};

use kvim_language::LanguageFormatter;
use kvim_path::WorktreeRelativePath;
use kvim_workspace::{BufferId, FilePath, FileTarget};

use super::Session;
use crate::language::formatter;

/// Which files the file commands of one editor reach.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FileReach {
    /// Files below the worktree root alone. A link that leaves the root is
    /// refused.
    #[default]
    Workspace,
    /// Every file that the user names, also outside the root.
    AnyPath,
}

impl Session {
    /// Sets which files the file commands reach.
    #[must_use]
    pub fn with_file_reach(mut self, reach: FileReach) -> Self {
        self.file_reach = reach;
        self
    }

    /// Returns the request path of one typed path, or the reason why the border
    /// of the editor refuses it.
    pub(super) fn file_path(&self, typed: &Path) -> Result<FilePath, String> {
        if self.file_reach == FileReach::AnyPath {
            return Ok(FilePath::Named(typed.to_path_buf()));
        }
        let relative = if typed.is_absolute() {
            typed.strip_prefix(self.root.as_path())
        } else {
            Ok(typed)
        };
        relative
            .map_err(|_| "the path is outside the worktree".to_owned())
            .map(|path| {
                path.components()
                    .filter_map(|component| match component {
                        Component::CurDir => None,
                        other => Some(other.as_os_str()),
                    })
                    .collect::<PathBuf>()
            })
            .and_then(|path| WorktreeRelativePath::new(path).map_err(|error| error.to_string()))
            .map(FilePath::Contained)
    }

    /// Returns the request path of one contained path, such as a row of the file
    /// tree. A link there leads outside the root only as far as the reach goes.
    pub(super) fn reached_path(&self, path: WorktreeRelativePath) -> FilePath {
        match self.file_reach {
            FileReach::Workspace => FilePath::Contained(path),
            FileReach::AnyPath => FilePath::Named(path.as_path().to_path_buf()),
        }
    }

    /// Returns the path of the document that a language server holds for one
    /// buffer. A buffer without a file, and a file outside the root, has none.
    pub(super) fn document_path(&self, buffer: BufferId) -> Option<PathBuf> {
        let target = self.buffers.get(buffer)?.target()?;
        target.contained()?;
        Some(target.as_path().to_path_buf())
    }

    /// Returns the directory in which the formatter of one file runs.
    ///
    /// A file of the workspace takes the workspace root, where the project
    /// keeps the configuration of its formatters. A file outside the
    /// workspace takes its own directory, because the workspace does not
    /// describe it.
    pub(super) fn formatter_directory(&self, target: &FileTarget) -> PathBuf {
        let outside = target.contained().is_none();
        match target.as_path().parent() {
            Some(parent) if outside => parent.to_path_buf(),
            _ => self.root.as_path().to_path_buf(),
        }
    }

    /// Returns the formatter that can serve one buffer.
    ///
    /// A formatting server holds no document of a file outside the root, so only
    /// an external formatter serves such a file.
    pub(super) fn buffer_formatter(&self, buffer: BufferId) -> Option<LanguageFormatter> {
        let target = self.buffers.get(buffer)?.target();
        let found = formatter(self.languages, target.map(FileTarget::as_path))?;
        let outside = target.is_some_and(|target| target.contained().is_none());
        match found {
            LanguageFormatter::Server(_) if outside => None,
            found => Some(found),
        }
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
