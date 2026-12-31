//! The saves of the session: one buffer, a copy at a typed path, every
//! modified buffer, and the format that runs before a save.
//!
//! See `docs/files.md` and `docs/language-services.md`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvim_language::{
    FormattedDocument, FormatterFailure, FormatterFault, FormatterRequest, LanguageFormatter,
};
use kvim_workspace::{
    BufferId, DurableOutcome, FileBuffer, FileIdentity, FilePath, FileRequest, FileTarget,
    SaveApplyOutcome, SaveAsRequest, SaveError, SaveIntent, SaveRequest, SavedBuffer, WriteNotice,
    render_content,
};

use crate::embed::{EditorAccess, Refusal};
use crate::language::{
    AfterSave, FormatOnSave, LanguageQuery, LanguageRequest, NamedPath, Origin, OwnSave,
    PendingQuery, QueryPurpose, formatter,
};
use crate::session::Session;
use crate::session::close::UnsavedChanges;
use crate::session::command_line::PathSyntax;
use crate::session::confirm::{Confirmation, ConfirmedAction, OpenQuestion};
use crate::session::file_ops::{
    BlockingFile, FILE_OPERATION_RUNNING_NOTE, PendingFile, WaitingWrite,
};
use crate::session::messages::MessageLevel;
use crate::session::messages::failure_text;
use crate::session::types::{JOB_FORMATTER, JOB_OBSOLETE, Redraw, RunState};
use crate::session::waiting::SaveWait;

/// The step that a waiting save starts with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveStep {
    /// The save formats first when its buffer asks.
    Format(SaveIntent),
    /// No format runs, or it already ended with this state.
    Write(FormatBeforeSave, SaveGoal),
}

/// What one save writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveGoal {
    /// The file of the buffer, as `:w` and `:w!` ask.
    Own(SaveIntent),
    /// The file of the buffer, over exactly the content that the user
    /// approved to lose (D-009).
    Approved(FileIdentity),
    /// The path that `:w <path>` named.
    Path {
        path: FilePath,
        /// The path text of the user, which every message shows.
        typed: PathBuf,
        intent: SaveIntent,
        /// Whether the format before this save already ran or has nothing to
        /// do.
        formatted: bool,
    },
}

/// The write of every modified buffer, which runs one save at a time.
///
/// The editor runs one file operation at a time, so the run keeps the buffers
/// that still wait for their save. The queue holds one entry for each loaded
/// buffer at most, so it needs no bound of its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaveAllRun {
    /// The buffers that still wait for their save, in queue order.
    pub(in crate::session) remaining: Vec<BufferId>,
    /// The buffers that the run wrote.
    written: usize,
    /// The writes that failed. The run goes on past each one, as in Neovim.
    failures: Option<RunFailures>,
    /// The modified buffers that hold no file name, so the run skips them.
    unnamed: usize,
    /// The refusals that each write passes over.
    intent: SaveIntent,
    /// What follows the run.
    pub(in crate::session) end: RunEnd,
}

/// The failed writes of one run. The editor log holds the text of each one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunFailures {
    /// The message of the first failure.
    first: String,
    /// The number of later failures.
    others: usize,
}

impl SaveAllRun {
    fn record_failure(&mut self, message: &str) {
        match &mut self.failures {
            Some(failures) => failures.others = failures.others.saturating_add(1),
            None => {
                self.failures = Some(RunFailures {
                    first: message.to_owned(),
                    others: 0,
                });
            }
        }
    }

    /// Reports whether a modified buffer stays unsaved for a reason that the
    /// report must name.
    const fn is_incomplete(&self) -> bool {
        self.failures.is_some() || self.unnamed > 0
    }

    /// Returns the report of the complete run, or `None` when it has nothing to
    /// say.
    fn report(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.written > 0 {
            let noun = if self.written == 1 {
                "buffer"
            } else {
                "buffers"
            };
            parts.push(format!("{} {noun} written", self.written));
        }
        if let Some(RunFailures { first, others }) = &self.failures {
            parts.push(first.clone());
            match others {
                0 => {}
                1 => parts.push("1 more buffer not saved".to_owned()),
                others => parts.push(format!("{others} more buffers not saved")),
            }
        }
        match self.unnamed {
            0 => {}
            1 => parts.push("1 buffer holds no file name".to_owned()),
            unnamed => parts.push(format!("{unnamed} buffers hold no file name")),
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// What follows the write of every modified buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum RunEnd {
    /// The editor stays, as for `:wa`.
    Stay,
    /// The editor quits as `:qa` does, as for `:wqa`. Input waits for such a
    /// run (D-017).
    Quit,
}

/// Whether one save of a write of every modified buffer wrote its file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum SaveRun {
    Written,
    /// The user kept the file that changed on disk.
    Kept,
}

/// What the save report names about the format that ran before it.
///
/// The save writes the message line after the format, so a format that writes
/// its own message loses it to the save report. The format therefore hands its
/// state to the save, and the save names that state beside its own result. The
/// note qualifies a message that every save writes, so it adds no message and
/// repeats none. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FormatBeforeSave {
    /// The save reports its own result alone.
    ///
    /// The formatter produced the content that the save writes, the buffer
    /// already matched its formatter, or no format ran before this save.
    Silent,
    /// The host holds no such program, which is a normal state.
    NotInstalled,
    /// The formatter produced no usable document, for the stated cause.
    Failed(FormatterFault),
    /// The user stopped the format with `Ctrl-C`.
    Stopped,
}

impl FormatBeforeSave {
    /// Returns the state that one failed run of an external formatter leaves.
    ///
    /// An obsolete answer stays silent. The user typed while the formatter ran,
    /// and the save writes exactly the content that the user typed.
    #[must_use]
    const fn of(failure: FormatterFailure) -> Self {
        match failure {
            FormatterFailure::NotInstalled => Self::NotInstalled,
            FormatterFailure::Failed(fault) => Self::Failed(fault),
            FormatterFailure::Obsolete => Self::Silent,
        }
    }

    /// Returns the reason that the save report names after its own result.
    #[must_use]
    fn reason(self) -> Option<String> {
        match self {
            Self::Silent => None,
            Self::NotInstalled => Some(FORMATTER_MISSING_NOTE.to_owned()),
            Self::Failed(fault) => Some(format!("{FORMATTER_FAILED_NOTE} ({fault})")),
            Self::Stopped => Some(FORMATTER_STOPPED_NOTE.to_owned()),
        }
    }

    /// Returns the level of the save report that carries this state.
    ///
    /// A formatter that the host does not hold is a normal state, so the save
    /// keeps the level of an ordinary report. A formatter that refused the
    /// document needs attention.
    #[must_use]
    const fn level(self) -> MessageLevel {
        match self {
            Self::Silent | Self::NotInstalled | Self::Stopped => MessageLevel::Info,
            Self::Failed(_) => MessageLevel::Warning,
        }
    }
}

impl Session {
    /// Takes the formatter run that the bounded process service must run.
    ///
    /// The session never starts the program itself, so the run leaves the
    /// session as a request and returns as one formatted document. See
    /// `docs/language-services.md`.
    pub fn take_format_request(&mut self) -> Option<FormatterRequest> {
        self.language.take_format_request()
    }

    /// Applies one completed run of the external formatter of one buffer.
    ///
    /// A refused submission and a failed program both reach this entry point as
    /// a typed failure. The save that waited for the formatter follows every
    /// path, so no formatter state ever loses the content that the user typed.
    /// The save report names the failure, because the save writes the message
    /// line after this transition.
    #[must_use]
    pub fn apply_format_result(
        &mut self,
        result: Result<Option<FormattedDocument>, FormatterFailure>,
    ) -> Redraw {
        let Some(pending) = self.language.take_format() else {
            // No save waits for this answer, so it changes nothing.
            return Redraw::Skipped;
        };
        let (formatted, format) = match result {
            Ok(Some(document)) => (
                self.commit_format(pending.buffer, &document),
                FormatBeforeSave::Silent,
            ),
            // The buffer already matches its formatter.
            Ok(None) => (Redraw::Skipped, FormatBeforeSave::Silent),
            Err(failure) => {
                // The save report names every other failure, so the log holds
                // the one answer that reaches no message line.
                if matches!(failure, FormatterFailure::Obsolete) {
                    self.record_job(JOB_FORMATTER, MessageLevel::Info, JOB_OBSOLETE);
                }
                (Redraw::Skipped, FormatBeforeSave::of(failure))
            }
        };
        self.finish_format(pending.buffer, pending.save, pending.name, format)
            .or(formatted)
    }

    /// Saves one buffer to its own file, after its format when it asks for one.
    pub(in crate::session) fn start_own_save(&mut self, buffer: BufferId, save: OwnSave) -> Redraw {
        if self.formats_before_save(buffer) {
            self.request_format(buffer, save)
        } else {
            self.save_formatted(buffer, save, FormatBeforeSave::Silent)
        }
    }

    /// Writes the buffer after its format step, and starts what waited for it.
    pub(in crate::session) fn finish_format(
        &mut self,
        buffer: BufferId,
        save: OwnSave,
        name: Option<NamedPath>,
        format: FormatBeforeSave,
    ) -> Redraw {
        let goal = match name {
            None => SaveGoal::Own(save.intent),
            Some(name) => SaveGoal::Path {
                path: name.path,
                typed: name.typed,
                intent: save.intent,
                formatted: true,
            },
        };
        // The editor accepted this save already, so a running file operation
        // never refuses it.
        if save.then == AfterSave::Stay
            && self.files.activity.is_busy()
            && self.buffers.get(buffer).is_some()
        {
            return self.wait_write(WaitingWrite::Buffer {
                buffer,
                step: SaveStep::Write(format, goal),
                run: None,
            });
        }
        let saved = if self.buffers.get(buffer).is_some() {
            self.start_buffer_save(buffer, save.then, format, None, goal)
        } else {
            Redraw::Skipped
        };
        self.start_waiting().or(saved)
    }

    /// Returns the step that closes the window which asks for this save.
    pub(in crate::session) fn close_after_save(&self) -> AfterSave {
        AfterSave::CloseWindow(self.windows.focused_region())
    }

    /// Saves the active buffer, and formats it first when the buffer asks.
    ///
    /// A formatter failure, a timeout, and an obsolete answer all still save
    /// the buffer, so the user never loses work to a language server. See
    /// `docs/language-services.md`.
    pub(in crate::session) fn save_active(
        &mut self,
        then: AfterSave,
        intent: SaveIntent,
    ) -> Redraw {
        if let Some(redraw) = self.defer_save(then, SaveStep::Format(intent)) {
            return redraw;
        }
        let save = OwnSave { then, intent };
        if self.formats_before_save(self.active()) {
            return self.request_format(self.active(), save);
        }
        self.save_formatted(self.active(), save, FormatBeforeSave::Silent)
    }

    /// Writes the active buffer to a path that the user named.
    ///
    /// The worker resolves the path. It asks for the format of `:w` when the
    /// path leads to the file of the buffer or names a buffer without a file.
    /// A copy leaves the buffer as it is, so it never formats.
    pub(in crate::session) fn save_to(
        &mut self,
        typed: PathBuf,
        syntax: PathSyntax,
        intent: SaveIntent,
        then: AfterSave,
    ) -> Redraw {
        let expanded = match self.command_path(syntax, &typed, "save") {
            Ok(path) => path,
            Err(redraw) => return redraw,
        };
        // A trailing separator names a directory, which the contained form of
        // the path would drop.
        let requested = if expanded.as_os_str().as_encoded_bytes().ends_with(b"/") {
            Err(SaveError::Directory.to_string())
        } else {
            self.file_path(&expanded)
        };
        let path = match requested {
            Ok(path) => path,
            Err(reason) => {
                self.set_message(
                    failure_text("save", reason, &self.shown_path(&typed)),
                    MessageLevel::Error,
                );
                return Redraw::Needed;
            }
        };
        let goal = SaveGoal::Path {
            path,
            typed,
            intent,
            formatted: false,
        };
        let step = SaveStep::Write(FormatBeforeSave::Silent, goal.clone());
        if let Some(redraw) = self.defer_save(then, step) {
            return redraw;
        }
        self.start_buffer_save(self.active(), then, FormatBeforeSave::Silent, None, goal)
    }

    /// Runs the format that a save to a path asked for.
    pub(in crate::session) fn format_before_path_save(
        &mut self,
        buffer: BufferId,
        target: FileTarget,
        pending: Option<PendingFile>,
    ) -> Redraw {
        // The save wrote nothing, so it frees the slot of its file fact.
        let slot = self.files.activity.take_slot();
        self.release_slot(slot);
        let Some(PendingFile::Save {
            then,
            goal:
                SaveGoal::Path {
                    path,
                    typed,
                    intent,
                    ..
                },
            ..
        }) = pending
        else {
            debug_assert!(false, "only a save to a path asks for its format");
            return Redraw::Skipped;
        };
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let save = OwnSave { then, intent };
        if file.path().is_some() {
            // The path leads to the file of the buffer, so this is `:w`.
            return if self.formats_before_save(buffer) {
                self.request_format(buffer, save)
            } else {
                self.save_formatted(buffer, save, FormatBeforeSave::Silent)
            };
        }
        // A formatting server holds no document of a buffer without a file, so
        // only an external formatter runs before the buffer has its name.
        let external = match formatter(self.analysis.languages, Some(target.as_path())) {
            Some(LanguageFormatter::External(declaration)) if !self.language.formats() => {
                Some(declaration)
            }
            Some(_) | None => None,
        };
        let Some(declaration) = external else {
            let goal = SaveGoal::Path {
                path,
                typed,
                intent,
                formatted: true,
            };
            return self.start_buffer_save(buffer, then, FormatBeforeSave::Silent, None, goal);
        };
        let request = FormatterRequest::new(
            declaration,
            target.as_path().to_path_buf(),
            file.text().revision(),
            file.text().to_string(),
        )
        .in_directory(self.formatter_directory(&target));
        let name = NamedPath { path, typed };
        self.language
            .start_format(buffer, save, Some(name), request);
        Redraw::Needed
    }

    /// Refuses a save that cannot start, or holds a closing save until it can.
    /// Returns `None` when the save starts now.
    fn defer_save(&mut self, then: AfterSave, step: SaveStep) -> Option<Redraw> {
        if self.env.access == EditorAccess::ViewOnly {
            return Some(self.refuse(Refusal::ViewOnly));
        }
        // The write itself reserves the slot that publishes its fact. The queue
        // has no fixed size, so no capacity check runs here. See
        // `docs/embedding.md`.
        match then {
            AfterSave::Stay if self.save_behind_format().is_some() => {
                self.set_message("one save is already running", MessageLevel::Warning);
                Some(Redraw::Needed)
            }
            AfterSave::Stay if self.write_waits() => Some(self.refuse_running_file_operation()),
            // No part of a save, its format included, runs beside a tree change.
            AfterSave::Stay
                if matches!(
                    self.files.activity.pending(),
                    Some(PendingFile::TreeChange { .. })
                ) =>
            {
                Some(self.wait_write(WaitingWrite::Buffer {
                    buffer: self.active(),
                    step,
                    run: None,
                }))
            }
            AfterSave::CloseWindow(window) if self.closing_save_blocked() => {
                Some(self.wait_blocking(BlockingFile::CloseSave {
                    buffer: self.active(),
                    window,
                    step,
                }))
            }
            AfterSave::Stay | AfterSave::CloseWindow(_) => None,
        }
    }

    /// Returns the buffer and the step of the save that waits for its formatter
    /// answer, or `None` while no save waits for one.
    pub(in crate::session) fn save_behind_format(&self) -> Option<(BufferId, OwnSave)> {
        let query = match self.language.pending {
            Some(PendingQuery {
                origin,
                purpose: QueryPurpose::FormatBeforeSave(save),
                ..
            }) => Some((origin.buffer, save)),
            Some(_) | None => None,
        };
        self.language.save_behind_format().or(query)
    }

    /// Reports whether a save that the user asked for is not finished, so it
    /// formats, waits, or writes. `None` asks about the save of any buffer.
    ///
    /// An operation that discards text, closes a buffer or a window, or quits
    /// waits for that save, because it must see the state after it (D-017).
    pub(in crate::session) fn save_pending(&self, buffer: Option<BufferId>) -> bool {
        let affects = |saved: BufferId| buffer.is_none_or(|buffer| buffer == saved);
        let formats = self
            .save_behind_format()
            .is_some_and(|(saved, _)| affects(saved));
        let writes = match self.files.activity.pending() {
            Some(PendingFile::Save { buffer, run, .. }) => {
                affects(*buffer)
                    || run
                        .as_ref()
                        .is_some_and(|run| run.remaining.iter().any(|&next| affects(next)))
            }
            _ => false,
        };
        let asks = match &self.confirmation.open {
            Some(OpenQuestion::Confirm(Confirmation {
                action: ConfirmedAction::OverwriteChanged { buffer, run, .. },
                ..
            })) => {
                affects(*buffer)
                    || run
                        .as_ref()
                        .is_some_and(|run| run.remaining.iter().any(|&next| affects(next)))
            }
            _ => false,
        };
        let waits = self.files.waiting.writes.iter().any(|write| match write {
            WaitingWrite::Buffer { buffer, .. } => affects(*buffer),
            WaitingWrite::All { .. } => true,
        }) || matches!(
            &self.files.waiting.blocking,
            Some(BlockingFile::CloseSave { buffer, .. }) if affects(*buffer)
        );
        formats || writes || waits || asks
    }

    /// Reports whether the active buffer formats before its next save.
    ///
    /// A buffer that no formatter serves, and a buffer whose question would
    /// replace another running question, saves without a format instead. The
    /// formatter test covers a buffer without a file name and a path that no
    /// adapter owns, so neither one starts a question that no formatter can
    /// answer. The per-buffer state stays unchanged in every case. See
    /// `docs/language-services.md`.
    fn formats_before_save(&self, buffer: BufferId) -> bool {
        if self.formats_through_server() || self.language.formats() {
            return false;
        }
        if self.buffer_formatter(buffer).is_none() {
            return false;
        }
        self.format_on_save(buffer) == FormatOnSave::Enabled
    }

    /// Formats one buffer before its save.
    ///
    /// An external formatter takes precedence over a formatting server, so the
    /// adapter of the path decides which path runs. See
    /// `docs/language-services.md`.
    fn request_format(&mut self, buffer: BufferId, save: OwnSave) -> Redraw {
        if self.env.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        // A waiting save can find its buffer closed, and then writes nothing.
        let Some(file) = self.buffers.get(buffer) else {
            return Redraw::Skipped;
        };
        let Some(path) = file.path().map(Path::to_path_buf) else {
            debug_assert!(
                false,
                "the caller checked that the buffer holds a file name"
            );
            return self.save_formatted(buffer, save, FormatBeforeSave::Silent);
        };
        let revision = file.text().revision();
        if let Some(LanguageFormatter::External(declaration)) =
            formatter(self.analysis.languages, Some(&path))
        {
            // The run carries the exact text of this version, because the
            // answer replaces that text.
            let content = file.text().to_string();
            let directory = file.target().map_or_else(
                || self.env.root.as_path().to_path_buf(),
                |target| self.formatter_directory(target),
            );
            let request = FormatterRequest::new(declaration, path, file.text().revision(), content)
                .in_directory(directory);
            self.language.start_format(buffer, save, None, request);
            return Redraw::Needed;
        }
        let origin = Origin {
            buffer,
            window: self.windows.focused_window(),
            revision,
        };
        // A save must not wait behind a question about one position.
        let replaced = self.drop_position_question();
        self.language.pending = Some(PendingQuery::new(
            origin,
            QueryPurpose::FormatBeforeSave(save),
            path.clone(),
        ));
        self.queue_language(LanguageRequest::Query {
            buffer,
            path,
            revision,
            query: LanguageQuery::Format,
        });
        replaced.or(Redraw::Needed)
    }

    /// Writes the buffer that one save asked for, after its format step.
    ///
    /// The buffer can leave the list while the formatter runs. It then held no
    /// unsaved change, so nothing is left to write.
    fn save_formatted(
        &mut self,
        buffer: BufferId,
        save: OwnSave,
        format: FormatBeforeSave,
    ) -> Redraw {
        let goal = SaveGoal::Own(save.intent);
        self.start_buffer_save(buffer, save.then, format, None, goal)
    }

    /// Writes one named buffer and runs the step that follows the save.
    ///
    /// The write of every modified buffer reaches a buffer that is not the
    /// active one, so the caller names the buffer that the request carries.
    pub(in crate::session) fn start_buffer_save(
        &mut self,
        buffer: BufferId,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
        goal: SaveGoal,
    ) -> Redraw {
        if self.env.access == EditorAccess::ViewOnly {
            let redraw = self.refuse(Refusal::ViewOnly);
            return self.fail_start(buffer, Refusal::ViewOnly.note(), run, redraw);
        }
        let Some(file) = self.buffers.get(buffer) else {
            // A closed buffer held no unsaved text, so the run goes on. Each
            // step takes one buffer out of the run, which bounds the depth.
            return run.map_or(Redraw::Skipped, |run| {
                self.advance_save_all(run, SaveRun::Kept)
            });
        };
        let revision = file.text().revision();
        // Build the complete request before the operation starts, so a rejected
        // save never changes the buffer.
        let notice = WriteNotice::default();
        let Some(request) = self.save_request(buffer, &goal, &notice) else {
            self.set_message(NO_FILE_NAME_NOTE, MessageLevel::Error);
            return self.fail_start(buffer, NO_FILE_NAME_NOTE, run, Redraw::Needed);
        };
        // The write owns the slot of its `FileWritten` fact before the write
        // starts, so a completed write can never lose that fact. A saturated
        // outbox refuses the save before the filesystem sees it. See
        // `docs/embedding.md`.
        if let Some(running) = self.files.activity.pending() {
            // A save waits behind a write that `Ctrl-C` released.
            let writes = matches!(
                running,
                PendingFile::Save {
                    wait: SaveWait::Attached,
                    ..
                }
            );
            return match then {
                AfterSave::CloseWindow(window) => self.wait_blocking(BlockingFile::CloseSave {
                    buffer,
                    window,
                    step: SaveStep::Write(format, goal),
                }),
                AfterSave::Stay if writes || self.write_waits() => {
                    let redraw = self.refuse_running_file_operation();
                    self.fail_start(buffer, FILE_OPERATION_RUNNING_NOTE, run, redraw)
                }
                AfterSave::Stay => self.wait_write(WaitingWrite::Buffer {
                    buffer,
                    step: SaveStep::Write(format, goal),
                    run,
                }),
            };
        }
        debug_assert!(
            !self.files.activity.holds_slot(),
            "the editor runs one file operation at a time"
        );
        let slot = self.out.reduction.events.reserve();
        let redraw = self.start_file_request(
            request,
            PendingFile::Save {
                buffer,
                then,
                format,
                run,
                goal,
                wait: SaveWait::Attached,
                notice,
                revision,
            },
        );
        self.files.activity.hold_slot(slot);
        redraw
    }

    /// Counts a save that could not start as a failure of its run, so the run
    /// still reports and goes on. A single save keeps the report `redraw`.
    fn fail_start(
        &mut self,
        buffer: BufferId,
        reason: &str,
        run: Option<SaveAllRun>,
        redraw: Redraw,
    ) -> Redraw {
        let Some(run) = run else {
            return redraw;
        };
        let name = self
            .buffers
            .get(buffer)
            .map_or_else(String::new, |file| file.name().to_owned());
        self.fail_save(failure_text("save", reason, &name), Some(run))
    }

    /// Returns the request that writes one buffer, or `None` for a save of the
    /// own file of a buffer that holds no file.
    fn save_request(
        &self,
        buffer: BufferId,
        goal: &SaveGoal,
        notice: &WriteNotice,
    ) -> Option<FileRequest> {
        let file = self.buffers.get(buffer)?;
        let content = render_content(file.text());
        let revision = file.text().revision();
        let snapshot = file.text().clone();
        let files = self.env.settings.files;
        let state_directory = self.recovery.state_directory.clone();
        let (expected, intent) = match goal {
            SaveGoal::Own(intent) => (file.identity(), *intent),
            SaveGoal::Approved(found) => (Some(*found), SaveIntent::Checked),
            SaveGoal::Path {
                path,
                intent,
                formatted,
                ..
            } => {
                let format_first = !formatted
                    && match file.path() {
                        Some(_) => self.formats_before_save(buffer),
                        None => {
                            !self.formats_through_server()
                                && !self.language.formats()
                                && self.format_on_save(buffer) == FormatOnSave::Enabled
                        }
                    };
                let others = self
                    .buffers
                    .ids()
                    .into_iter()
                    .filter(|&other| other != buffer)
                    .filter_map(|other| self.buffers.get(other)?.target().cloned())
                    .collect();
                return Some(FileRequest::SaveAs(SaveAsRequest {
                    buffer,
                    root: Arc::clone(&self.env.root),
                    path: path.clone(),
                    own: file.target().map(|own| (own.clone(), file.identity())),
                    others,
                    content,
                    revision,
                    intent: *intent,
                    snapshot,
                    files,
                    state_directory,
                    format_first,
                    notice: notice.clone(),
                }));
            }
        };
        Some(FileRequest::Save(SaveRequest {
            buffer,
            target: file.target()?.clone(),
            content,
            revision,
            expected,
            intent,
            snapshot,
            files,
            state_directory,
            notice: notice.clone(),
        }))
    }

    /// Writes every modified buffer that holds a file name.
    ///
    /// The editor runs one file operation at a time, so the run collects its
    /// buffers first, starts the first save, and starts each later save from
    /// the completed one. A scratch buffer holds no file name, so no run ever
    /// queues it.
    ///
    /// No queued save formats first. A format asks the language server of the
    /// active buffer alone, and one question runs at a time, so a run of many
    /// buffers would answer for the wrong buffer. See
    /// `docs/language-services.md`.
    pub(in crate::session) fn save_all_buffers(
        &mut self,
        intent: SaveIntent,
        end: RunEnd,
    ) -> Redraw {
        if self.env.access == EditorAccess::ViewOnly {
            return self.refuse(Refusal::ViewOnly);
        }
        if self.files.activity.is_busy() {
            return self.wait_write(WaitingWrite::All { intent, end });
        }
        let (queued, unnamed): (Vec<BufferId>, Vec<BufferId>) = self
            .buffers
            .ids()
            .into_iter()
            .filter(|id| self.buffers.get(*id).is_some_and(FileBuffer::is_modified))
            .partition(|id| {
                self.buffers
                    .get(*id)
                    .is_some_and(|file| file.target().is_some())
            });
        let mut run = SaveAllRun {
            remaining: queued,
            written: 0,
            failures: None,
            unnamed: unnamed.len(),
            intent,
            end,
        };
        if run.remaining.is_empty() {
            if run.is_incomplete() || end == RunEnd::Quit {
                return self.finish_save_all(&run);
            }
            self.set_message("no modified buffer to save", MessageLevel::Info);
            return Redraw::Needed;
        }
        let first = run.remaining.remove(0);
        // The run travels with its save.
        self.start_buffer_save(
            first,
            AfterSave::Stay,
            FormatBeforeSave::Silent,
            Some(run),
            SaveGoal::Own(intent),
        )
    }

    /// Starts the next save of the running write of every modified buffer, or
    /// reports the complete run.
    pub(in crate::session) fn advance_save_all(
        &mut self,
        mut run: SaveAllRun,
        save: SaveRun,
    ) -> Redraw {
        if save == SaveRun::Written {
            run.written = run.written.saturating_add(1);
        }
        if run.remaining.is_empty() {
            return self.finish_save_all(&run);
        }
        let next = run.remaining.remove(0);
        let goal = SaveGoal::Own(run.intent);
        self.start_buffer_save(
            next,
            AfterSave::Stay,
            FormatBeforeSave::Silent,
            Some(run),
            goal,
        )
    }

    /// Reports one complete run, and quits when the run ends with a quit.
    fn finish_save_all(&mut self, run: &SaveAllRun) -> Redraw {
        let level = if run.is_incomplete() {
            MessageLevel::Error
        } else {
            MessageLevel::Info
        };
        if let Some(report) = run.report() {
            self.set_save_report(report, level);
        }
        if run.end == RunEnd::Stay {
            return Redraw::Needed;
        }
        // A file that the user kept or that failed leaves its buffer modified,
        // so the quit refuses it as `:qa` does.
        let redraw = self.quit_all(UnsavedChanges::Protect).or(Redraw::Needed);
        // The reason of a failed write stays on the message line.
        if run.is_incomplete()
            && self.run != RunState::Finished
            && let Some(report) = run.report()
        {
            self.set_save_report(report, level);
        }
        redraw
    }

    /// Publishes one completed save.
    ///
    /// The save writes the message line last, so its report also names a
    /// format that produced no document. A user therefore always reads whether
    /// the written file holds formatted content. See
    /// `docs/language-services.md`.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one distinct part of one finished save"
    )]
    pub(in crate::session) fn publish_save(
        &mut self,
        buffer: BufferId,
        (requested, written): (&Path, Option<&FileTarget>),
        outcome: DurableOutcome<SavedBuffer, SaveError>,
        then: AfterSave,
        format: FormatBeforeSave,
        run: Option<SaveAllRun>,
        goal: SaveGoal,
    ) -> Redraw {
        let slot = self.files.activity.take_slot();
        let saved = match outcome {
            DurableOutcome::Committed(saved) => saved,
            DurableOutcome::Unchanged(error) => {
                self.release_slot(slot);
                if let SaveError::Conflict { found } = error {
                    return self.ask_overwrite_changed(buffer, found, then, format, run);
                }
                let shown = match &goal {
                    SaveGoal::Path { typed, .. } => self.shown_path(typed),
                    SaveGoal::Own(_) | SaveGoal::Approved(_) => self.shown_path(requested),
                };
                let text = match error {
                    SaveError::Exists => {
                        format!("cannot save: {error}; use :w! {shown} to overwrite it")
                    }
                    _ => failure_text("save", error, &shown),
                };
                return self.fail_save(text, run);
            }
            DurableOutcome::Indeterminate(report) => {
                match written {
                    Some(written) => self.publish_save_reconciliation(slot, written.location()),
                    None => self.release_slot(slot),
                }
                self.sidebar.tree.refresh_all();
                self.files.reload_due = true;
                let text = match report.primary() {
                    // The file on disk is damaged, and the text names the way back.
                    SaveError::Partial { backup, .. } => format!(
                        "{} is only partly written; the old text is in {}",
                        self.shown_path(requested),
                        self.shown_path(backup)
                    ),
                    _ => failure_text("prove the save", report, &self.shown_path(requested)),
                };
                return self.fail_save(text, run);
            }
        };
        // The write reached the filesystem, so its mandatory fact publishes
        // through the slot that the save reserved. See `docs/embedding.md`.
        self.publish_write(slot, saved.target.location());
        let Some(target) = self.buffers.get_mut(buffer) else {
            // The buffer left the list while the save ran. The file holds its
            // text, so a running run counts the write and continues.
            return run.map_or(Redraw::Skipped, |run| {
                self.advance_save_all(run, SaveRun::Written)
            });
        };
        let undo_warning = saved.undo_warning;
        let lines = saved.lines;
        let name = saved.target.as_path().display().to_string();
        let bytes = saved.bytes;
        // A write to another path of a named buffer is a copy, which changes
        // nothing in the buffer.
        let copy = target.target().is_some_and(|own| *own != saved.target);
        let named = target.target().is_none();
        let applied = if copy {
            None
        } else {
            Some(target.apply_save(saved.target, saved.identity, saved.revision, &saved.content))
        };
        if named {
            // The new name selects the language, so the colors and the server
            // read the buffer again.
            self.analysis.buffers.remove(&buffer);
            self.language.mark_resync(buffer);
        }
        if !copy {
            self.notify_saved(buffer, saved.content);
        }
        // A current save deletes the record of the session. A stale one writes
        // the newer text.
        self.queue_recovery_checkpoint(buffer);
        // The saved file changed the working tree, so the recorded state of the
        // workspace changed with it.
        self.sidebar.tree.request_git_status();
        let written = format!("\"{name}\" {lines}L, {bytes}B written");
        // The message line clips at the terminal width, and a path is the one
        // unbounded part of the report. The reason therefore leads, so a narrow
        // terminal clips the path and never the state of the written file.
        let mut report = match format.reason() {
            Some(reason) => format!("{reason}; {written}"),
            None => written,
        };
        let mut level = format.level();
        // The save is correct without its undo file, and editing goes on with
        // the in-memory undo history. The report still names the cause.
        if let Some(warning) = undo_warning {
            report = format!("{report}; {warning}");
            level = MessageLevel::Warning;
        }
        self.set_save_report(report, level);
        // The run writes one buffer at a time, so the completed save starts the
        // next one. Every queued save stays, so no follow-up step runs here.
        if let Some(run) = run {
            return self.advance_save_all(run, SaveRun::Written);
        }
        // A stale apply means the buffer changed again while the save ran, so
        // the written file no longer holds the buffer text. The close does not
        // run then, because it could discard the text that the save missed.
        match (then, applied) {
            (AfterSave::Stay, _) | (AfterSave::CloseWindow(_), Some(SaveApplyOutcome::Stale)) => {
                Redraw::Needed
            }
            (AfterSave::CloseWindow(window), Some(SaveApplyOutcome::Current) | None) => {
                self.close_saved_window(window, buffer).or(Redraw::Needed)
            }
        }
    }

    /// Reports one failed write. A write of every modified buffer goes on with
    /// the next buffer.
    pub(in crate::session) fn fail_save(
        &mut self,
        text: String,
        run: Option<SaveAllRun>,
    ) -> Redraw {
        self.set_message(text.as_str(), MessageLevel::Error);
        match run {
            Some(mut run) => {
                run.record_failure(&text);
                self.advance_save_all(run, SaveRun::Kept)
            }
            None => Redraw::Needed,
        }
    }
}

/// The message that a save without a file name shows.
pub(in crate::session) const NO_FILE_NAME_NOTE: &str =
    "the buffer holds no file name; use :w <path> to name one";

/// The message that the format-on-save toggle of a buffer without a formatter
/// shows.
pub(in crate::session) const NO_FORMATTER_NOTE: &str = "no formatter serves this buffer";

/// The reason that the save report of a failed formatter run names.
pub(super) const FORMATTER_FAILED_NOTE: &str =
    "the formatter failed, so the file holds unformatted content";

/// The reason that the save report of a stopped format names.
pub(super) const FORMATTER_STOPPED_NOTE: &str =
    "the format was stopped, so the file holds unformatted content";

/// The reason that the save report of a formatter that is absent names.
pub(super) const FORMATTER_MISSING_NOTE: &str =
    "the formatter is not installed, so the file holds unformatted content";

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
