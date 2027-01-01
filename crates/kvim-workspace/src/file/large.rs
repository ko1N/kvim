//! The content of one save: a complete text, or the pieces of a large buffer.
//!
//! A whole file writes one text. A large buffer streams its pieces into the
//! staged file (`docs/large-files.md`, Saving). Its write in place first
//! writes the complete staged copy and then copies it over the target.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_std::fs as cap_fs;
use cap_std::fs::MetadataExt as _;
use kvim_core::{PageIndex, PagedText};

use super::{
    BACKUP_DIRECTORY, Job, SaveError, SaveFailure, SaveIntent, WriteNotice, create_named,
    remove_temporary,
};
use crate::open::{OpenRefusal, close_state_directory, create_private_directories, open_regular};
use crate::paged::{
    LargeSave, LargeSaved, PagedFile, require_free_space, view_pages, write_pieces,
};

/// What one save writes.
#[derive(Clone, Copy)]
pub(crate) enum Body<'a> {
    /// The complete text of a whole file.
    Text(&'a str),
    /// The pieces of a large buffer.
    Large(&'a LargeBody<'a>),
}

/// The pieces of one large buffer, and what their write left.
pub(crate) struct LargeBody<'a> {
    text: &'a PagedText,
    save: &'a LargeSave,
    notice: &'a WriteNotice,
    index: RefCell<Option<PageIndex>>,
    file: RefCell<Option<PagedFile>>,
    in_place: Cell<bool>,
}

impl<'a> LargeBody<'a> {
    pub(crate) const fn new(
        text: &'a PagedText,
        save: &'a LargeSave,
        notice: &'a WriteNotice,
    ) -> Self {
        Self {
            text,
            save,
            notice,
            index: RefCell::new(None),
            file: RefCell::new(None),
            in_place: Cell::new(false),
        }
    }

    /// Returns the new file of a committed save, with the pages of the view.
    pub(crate) fn finish(self) -> Option<LargeSaved> {
        let file = Arc::new(self.file.into_inner()?);
        let index = self.index.into_inner()?;
        let pages = view_pages(&file, &index, self.text, &self.save.view);
        Some(LargeSaved {
            file,
            index,
            pages,
            in_place: self.in_place.get(),
        })
    }

    fn stream(&self, out: &cap_fs::File) -> Result<(), SaveError> {
        let index = write_pieces(out, self.text, self.save, self.notice)?;
        *self.index.borrow_mut() = Some(index);
        Ok(())
    }

    fn open(&self, directory: &cap_fs::Dir, name: &Path) -> io::Result<()> {
        let (file, _) = PagedFile::open(directory, name)?;
        *self.file.borrow_mut() = Some(file);
        Ok(())
    }
}

impl Body<'_> {
    /// Returns the text of a whole file. The write in place of a large buffer
    /// takes another path and never asks.
    pub(super) const fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Large(_) => "",
        }
    }

    /// Refuses a large save that the file system has no space for.
    pub(super) fn check_space(&self, directory: &cap_fs::Dir) -> Result<(), SaveError> {
        match self {
            Self::Text(_) => Ok(()),
            Self::Large(large) => {
                require_free_space(directory, large.text.logical_len_bytes() as u64)
                    .map_err(SaveError::Write)
            }
        }
    }

    /// Writes the content into the staged file.
    pub(super) fn write(&self, mut file: &cap_fs::File) -> Result<(), SaveError> {
        match self {
            Self::Text(text) => file.write_all(text.as_bytes()).map_err(SaveError::Write),
            Self::Large(large) => large.stream(file),
        }
    }

    /// Takes the complete staged file in front of its rename. A large buffer
    /// opens it, so the buffer reads exactly the file that the save wrote.
    pub(super) fn staged(&self, directory: &cap_fs::Dir, name: &Path) -> Result<(), SaveError> {
        match self {
            Self::Text(_) => Ok(()),
            Self::Large(large) => large.open(directory, name).map_err(SaveError::Write),
        }
    }
}

impl Job<'_> {
    /// Creates the staged copy of a write in place: beside the target, or
    /// below the state directory when the directory of the target takes none.
    fn stage_copy(&self) -> io::Result<(cap_fs::Dir, OsString, PathBuf, cap_fs::File)> {
        let beside = match create_named(self.directory, "new") {
            Ok((name, file)) => {
                let path = self.target.as_path().with_file_name(&name);
                return Ok((self.directory.try_clone()?, name, path, file));
            }
            Err(error) => error,
        };
        let Some(state) = self.state_directory else {
            return Err(beside);
        };
        let path = state.join(BACKUP_DIRECTORY);
        create_private_directories(&path)?;
        close_state_directory(state);
        let directory = cap_fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
        let (name, file) = create_named(&directory, "new")?;
        let path = path.join(&name);
        Ok((directory, name, path, file))
    }

    /// Truncates the target and copies the staged file into it.
    fn copy_over(&self, staged: &cap_fs::Dir, name: &Path) -> io::Result<()> {
        let mut options = cap_fs::OpenOptions::new();
        options.write(true).create(self.existing.is_none());
        let (target, _) = open_regular(self.directory, Path::new(self.name), &mut options)
            .map_err(|refusal| match refusal {
                OpenRefusal::Io(error) => error,
                OpenRefusal::Directory | OpenRefusal::Special => {
                    io::Error::other(SaveError::UnsupportedKind)
                }
            })?;
        target.set_len(0)?;
        // The copy of two files of the system copies no data where the file
        // system shares extents.
        let (mut source, mut target) = (staged.open(name)?.into_std(), target.into_std());
        io::copy(&mut source, &mut target)?;
        target.sync_all()
    }

    /// Writes the pieces of a large buffer into the file itself.
    ///
    /// The complete staged copy is durable before the first byte of the
    /// target changes. It is the backup copy of this write: a failed copy
    /// leaves it, and the message names it.
    pub(super) fn write_large_in_place(&self, large: &LargeBody<'_>) -> Result<(), SaveFailure> {
        let (directory, name, path, staged) = self.stage_copy().map_err(SaveError::Backup)?;
        let name = Path::new(&name);
        let filled = large
            .stream(&staged)
            .and_then(|()| staged.sync_all().map_err(SaveError::Write))
            .and_then(|()| self.revalidate());
        drop(staged);
        if let Err(error) = filled {
            let recovery = remove_temporary(&directory, name, self.target);
            return Err(if recovery.is_empty() {
                SaveFailure::Unchanged(error)
            } else {
                SaveFailure::Indeterminate {
                    primary: error,
                    recovery,
                }
            });
        }
        // Only a forced save reaches a file without the write bit of its owner.
        let read_only = self
            .existing
            .map(|metadata| metadata.mode() & 0o7777)
            .filter(|mode| self.intent == SaveIntent::Force && mode & 0o200 == 0);
        if let Some(mode) = read_only {
            self.set_mode_at(mode | 0o200).map_err(SaveError::Write)?;
        }
        let copied = self
            .copy_over(&directory, name)
            .and_then(|()| read_only.map_or(Ok(()), |mode| self.set_mode_at(mode)))
            .and_then(|()| large.open(self.directory, Path::new(self.name)));
        if let Err(source) = copied {
            let text = format!(
                "the file is only partly written; the complete new text is in {}: {source}",
                path.display()
            );
            return Err(SaveFailure::Indeterminate {
                primary: SaveError::Write(io::Error::new(source.kind(), text)),
                recovery: Vec::new(),
            });
        }
        large.in_place.set(true);
        let recovery = remove_temporary(&directory, name, self.target);
        if recovery.is_empty() {
            Ok(())
        } else {
            Err(SaveFailure::Indeterminate {
                primary: SaveError::Write(io::Error::other("the staged copy stayed")),
                recovery,
            })
        }
    }
}
