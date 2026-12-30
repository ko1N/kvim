//! How far the file commands reach, and what a file outside the root gets.
//!
//! The session turns every path that the user names into one [`FilePath`] here,
//! and the file worker resolves it. A file outside the root starts no language
//! server. It joins the session of the server that named it in a definition
//! answer. See `docs/files.md`.

use std::path::{Component, Path, PathBuf};

use kvim_language::{LanguageFormatter, LanguageServerId};
use kvim_path::WorktreeRelativePath;
use kvim_workspace::{BufferId, FileBuffer, FilePath, FileTarget};

use super::Session;
use crate::language::{LanguageRoute, formatter};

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
    /// buffer. A buffer without a file has none. A file outside the root has
    /// one only after a definition answer named it.
    pub(super) fn document_path(&self, buffer: BufferId) -> Option<PathBuf> {
        let target = self.buffers.get(buffer)?.target()?;
        let served =
            target.contained().is_some() || self.language.route_of(target.as_path()).is_some();
        served.then(|| target.as_path().to_path_buf())
    }

    /// Lets the server that named a jump target serve its buffer.
    ///
    /// A file outside the workspace that a definition answer named joins the
    /// session of that server, as in Neovim, so a hover and a further jump
    /// work there too. A file of the workspace has its sessions already.
    pub(super) fn serve_jump_target(
        &mut self,
        buffer: BufferId,
        origin: BufferId,
        server: LanguageServerId,
    ) {
        let Some(target) = self.buffers.get(buffer).and_then(FileBuffer::target) else {
            return;
        };
        let document = target.as_path().to_path_buf();
        if target.contained().is_some() || self.language.route_of(&document).is_some() {
            return;
        }
        let Some(asked) = self.document_path(origin) else {
            return;
        };
        // A jump from one outside file to another stays with the workspace
        // document that selects the sessions.
        let origin = self
            .language
            .route_of(&asked)
            .map_or(asked.clone(), |route| route.origin.clone());
        self.language
            .route(document, LanguageRoute { origin, server });
        self.language.mark_resync(buffer);
    }

    /// Returns the session that serves one document outside the workspace, or
    /// `None` for a document whose own path selects its sessions.
    pub(crate) fn language_route(&self, document: &Path) -> Option<&LanguageRoute> {
        self.language.route_of(document)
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
    /// A formatting server holds a document of a file outside the root only
    /// after a jump into it, so an external formatter alone serves each other
    /// such file.
    pub(super) fn buffer_formatter(&self, buffer: BufferId) -> Option<LanguageFormatter> {
        let target = self.buffers.get(buffer)?.target();
        let found = formatter(self.languages, target.map(FileTarget::as_path))?;
        let unserved = target.is_some() && self.document_path(buffer).is_none();
        match found {
            LanguageFormatter::Server(_) if unserved => None,
            found => Some(found),
        }
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
