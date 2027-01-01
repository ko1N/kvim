//! The wait for slow work, and `Ctrl-C` that stops it (D-023, D-024).
//!
//! No file operation, formatter, or quit has a deadline that the user cannot
//! see or end. After [`WAIT_NOTICE_DELAY`] the message line names what kvim
//! waits for, and [`Session::stop_waiting`] ends that wait. Every kind of
//! background work that the user waits for reaches these two places.
//!
//! `Ctrl-C` follows Neovim: it ends a format before a save, and the save then
//! writes the unformatted text and keeps its close. It never takes a write
//! back. It drops the step that follows a write, and it ends the editor at once
//! when that step is a quit (D-024). See `docs/responsiveness.md`.

use std::path::PathBuf;
use std::time::Duration;

use kvim_workspace::{WriteEnd, WriteNotice};

use crate::session::file_ops::BlockingFile;
use crate::session::file_ops::save::SaveAllRun;
use crate::session::{RunEnd, WaitingWrite};

/// The wait after which the message line names what kvim waits for.
///
/// The user agreed this value (D-023).
pub const WAIT_NOTICE_DELAY: Duration = Duration::from_secs(1);

/// One background job that the driver must give up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoppedWork {
    /// The running file operation. Its thread may still wait in the system.
    File,
    /// The external formatter.
    Format,
    /// The clipboard read of a paste, or the write of a yank.
    Clipboard,
    /// The probe of the `:diagnostics` report.
    HostProbe,
    /// The command that a worker runs over text that is not resident.
    FarCommand,
}

/// Whether something still waits for a running save.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SaveWait {
    /// The step after the save still follows it.
    Attached,
    /// `Ctrl-C` dropped that step. The write goes on, and a later save of a
    /// buffer waits for it.
    Released,
}

/// One requested save or tree change that had no confirmed outcome when the
/// editor ended or began to end (D-024).
///
/// The worker of a running write can still finish it. [`Self::report`] reads
/// that fact when it is called, so call it after the last wait.
#[derive(Clone, Debug)]
pub struct UnconfirmedWrite(pub(in crate::session) Unconfirmed);

#[derive(Clone, Debug)]
pub(in crate::session) enum Unconfirmed {
    Save(UnconfirmedSave),
    Change {
        /// The first named entry.
        path: PathBuf,
        /// What the change does to it, such as `renamed`.
        participle: &'static str,
        /// The notice of the worker, or `None` when the change never started.
        running: Option<WriteNotice>,
    },
}

#[derive(Clone, Debug)]
pub(in crate::session) struct UnconfirmedSave {
    pub(in crate::session) path: PathBuf,
    /// The write of this file that ran.
    pub(in crate::session) running: Option<WriteNotice>,
    /// Whether a requested save of this file never started.
    pub(in crate::session) waits: bool,
    /// Whether the waiting save writes the file of its buffer.
    pub(in crate::session) own: bool,
    /// The running write that holds the current text of the buffer.
    pub(in crate::session) holding: Option<WriteNotice>,
    /// Whether a recovery record holds the text of the buffer.
    pub(in crate::session) recoverable: bool,
}

impl UnconfirmedWrite {
    pub(super) fn change(
        path: PathBuf,
        participle: &'static str,
        running: Option<WriteNotice>,
    ) -> Self {
        Self(Unconfirmed::Change {
            path,
            participle,
            running,
        })
    }

    /// Returns the report for the normal screen, or `None` when the write
    /// finished.
    #[must_use]
    pub fn report(&self) -> Option<String> {
        match &self.0 {
            Unconfirmed::Save(save) => save.report(),
            Unconfirmed::Change {
                path,
                participle,
                running,
            } => {
                let path = path.display();
                match running.as_ref().map(WriteNotice::end) {
                    Some(None | Some(WriteEnd::Unknown)) => {
                        Some(format!("cannot confirm that {path} was {participle}"))
                    }
                    Some(Some(WriteEnd::NotWritten)) | None => {
                        Some(format!("{path} was not {participle}"))
                    }
                    Some(Some(WriteEnd::Committed)) => None,
                }
            }
        }
    }
}

impl UnconfirmedSave {
    fn report(&self) -> Option<String> {
        let path = self.path.display();
        let held = self.holding.as_ref().and_then(WriteNotice::end) == Some(WriteEnd::Committed);
        let running = self.running.as_ref().map(|write| (write, write.end()));
        let (mut report, backup) = match running {
            Some((write, None | Some(WriteEnd::Unknown))) => {
                (format!("cannot confirm the save of {path}"), write.backup())
            }
            Some((_, Some(WriteEnd::NotWritten))) => (format!("{path} is not saved"), None),
            Some((_, Some(WriteEnd::Committed))) | None if self.waits && !(self.own && held) => {
                (format!("{path} is not saved"), None)
            }
            Some((_, Some(WriteEnd::Committed))) | None => return None,
        };
        // A committed write of the current text removes the recovery record.
        if self.recoverable && !held {
            report.push_str("; kvim keeps your text for recovery");
        }
        if let Some(backup) = backup {
            report.push_str(&format!("; the old text is in {}", backup.display()));
        }
        Some(report)
    }
}

/// Reports whether one waiting operation ends the editor.
pub(in crate::session) fn ends_editor(operation: &BlockingFile, last_window: bool) -> bool {
    match operation {
        BlockingFile::QuitAll { .. } => true,
        BlockingFile::CloseWindow { .. } | BlockingFile::CloseSave { .. } => last_window,
        BlockingFile::Open { .. }
        | BlockingFile::Reload { .. }
        | BlockingFile::RemoveBuffer { .. }
        | BlockingFile::TreeChange { .. } => false,
    }
}

/// Removes the quit that follows one waiting write.
pub(in crate::session) fn without_quit(write: &mut WaitingWrite) {
    match write {
        WaitingWrite::All { end, .. }
        | WaitingWrite::Buffer {
            run: Some(SaveAllRun { end, .. }),
            ..
        } => *end = RunEnd::Stay,
        WaitingWrite::Buffer { run: None, .. } => {}
    }
}
