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

use std::collections::BTreeSet;
use std::mem;
use std::path::PathBuf;
use std::time::Duration;

use kvim_input::{InputContext, Mode};
use kvim_workspace::{BufferId, FileTarget, WriteEnd, WriteNotice};

use super::clipboard_ops::ClipboardActivity;
use super::close::QuitScope;
use super::confirm::OpenQuestion;
use super::file_ops::BlockingFile;
use super::file_ops::reload::ReloadOrigin;
use super::file_ops::save::{FormatBeforeSave, SaveAllRun, SaveGoal, SaveStep};
use super::{
    AfterSave, ClipboardWork, ConfirmedAction, FileRequestFailure, InputRequest, Message,
    MessageLevel, PendingFile, Redraw, Reduction, RunEnd, Session, UnsavedChanges, WaitingWrite,
};

/// The wait after which the message line names what kvim waits for.
///
/// The user agreed this value (D-023).
pub const WAIT_NOTICE_DELAY: Duration = Duration::from_secs(1);

/// One continuous wait of the user.
#[derive(Debug)]
pub(super) struct Wait {
    since: Duration,
    /// The notice that this wait showed last, or that an unread error held back.
    noticed: Option<String>,
}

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
pub struct UnconfirmedWrite(Unconfirmed);

#[derive(Clone, Debug)]
enum Unconfirmed {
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
struct UnconfirmedSave {
    path: PathBuf,
    /// The write of this file that ran.
    running: Option<WriteNotice>,
    /// Whether a requested save of this file never started.
    waits: bool,
    /// Whether the waiting save writes the file of its buffer.
    own: bool,
    /// The running write that holds the current text of the buffer.
    holding: Option<WriteNotice>,
    /// Whether a recovery record holds the text of the buffer.
    recoverable: bool,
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

impl Session {
    /// Stops what the editor waits for, as `Ctrl-C` does.
    ///
    /// A host that resolves its own keys calls this for its `Ctrl-C`. A host
    /// that passes keys to [`Session::handle_event`] needs no call. The call
    /// changes nothing while the editor waits for nothing.
    pub fn stop_waiting(&mut self, now: Duration) -> Reduction {
        self.begin_input(now);
        let redraw = self.stop_waiting_work().unwrap_or(Redraw::Skipped);
        self.finish_input(redraw, now)
    }

    /// Stops the current wait. `None` leaves the `Ctrl-C` to its binding.
    pub(super) fn stop_waiting_work(&mut self) -> Option<Redraw> {
        // A visible question takes the key, and it answers with the safe choice.
        if self.confirmation.open.is_some() {
            return None;
        }
        self.stop_format_or_file_work().or_else(|| {
            let holds = self.holds_the_user();
            self.stop_question(!holds && self.stops_background_work(holds))
        })
    }

    /// Stops the format, the paste, the file work, or the held input that the
    /// editor waits for.
    fn stop_format_or_file_work(&mut self) -> Option<Redraw> {
        let holds = self.holds_the_user();
        if self.save_behind_format().is_some() {
            if !self.stops_background_work(holds) {
                return None;
            }
            self.release_waiting();
            let redraw = self.stop_format();
            // A plain save makes no input wait, so the key keeps its binding.
            return holds.then_some(redraw.or(Redraw::Needed));
        }
        if self.paste_reads_the_clipboard() {
            let _paste = self.clipboard.activity.finish();
            self.stopped_work.push(StoppedWork::Clipboard);
            self.drop_held_input();
            self.set_message("the paste was stopped", MessageLevel::Info);
            return Some(Redraw::Needed);
        }
        if self.copy_writes_the_clipboard() && self.stops_background_work(holds) {
            // The unnamed register keeps the value, so the stopped write loses
            // nothing, and the revision shows that no retry is due.
            let _copy = self.clipboard.activity.finish();
            self.stopped_work.push(StoppedWork::Clipboard);
            self.set_message("the clipboard write was stopped", MessageLevel::Info);
            return Some(Redraw::Needed);
        }
        if self.host_probe_waits() && self.stops_background_work(holds) {
            if self.stop_host_probe() {
                self.stopped_work.push(StoppedWork::HostProbe);
            }
            return Some(Redraw::Needed);
        }
        match self.files.activity.pending() {
            // A tree change that runs cannot be taken back. `Ctrl-C` drops
            // what follows it (D-023), and a quit ends the editor (D-024).
            Some(PendingFile::TreeChange { .. }) => {
                if self.quit_waits() {
                    return Some(self.quit_without_saves());
                }
                return holds.then(|| self.release_tree_change());
            }
            Some(PendingFile::Save { .. }) if self.save_is_waited_for() => {
                return Some(if self.quit_waits() {
                    self.quit_without_saves()
                } else {
                    self.release_save()
                });
            }
            Some(PendingFile::Save { .. }) | None => {}
            // A check that nothing waits for runs in the background.
            Some(_) if holds || self.write_waits() && self.stops_background_work(holds) => {
                return Some(self.stop_file_work());
            }
            Some(_) => {}
        }
        holds.then(|| {
            self.drop_held_input();
            Redraw::Needed
        })
    }

    /// Reports whether input waits or is held, so the user cannot go on.
    fn holds_the_user(&self) -> bool {
        self.has_held_input() || self.input_wait().is_some()
    }

    /// Reports whether `Ctrl-C` stops work that the user does not wait for.
    ///
    /// While input does not wait, `Ctrl-C` in Insert, Visual, a prompt, a
    /// picker, or a pending key sequence keeps its binding alone.
    fn stops_background_work(&self, holds: bool) -> bool {
        holds
            || matches!(
                self.resolver.context(),
                InputContext::Mode(Mode::Normal) | InputContext::Sidebar
            ) && self.resolver.pending_keys().is_empty()
                && self.resolver.snapshot().phases.is_idle()
    }

    /// Reports whether a paste reads the system clipboard.
    const fn paste_reads_the_clipboard(&self) -> bool {
        matches!(
            self.clipboard.activity,
            ClipboardActivity::Queued {
                work: ClipboardWork::Paste(_),
                ..
            } | ClipboardActivity::Running {
                work: ClipboardWork::Paste(_),
            }
        )
    }

    /// Reports whether a write of the unnamed register waits for the system
    /// clipboard (D-023: the user ends that wait with `Ctrl-C`).
    const fn copy_writes_the_clipboard(&self) -> bool {
        matches!(
            self.clipboard.activity,
            ClipboardActivity::Queued {
                work: ClipboardWork::Copy(_),
                ..
            } | ClipboardActivity::Running {
                work: ClipboardWork::Copy(_),
            }
        )
    }

    /// Drops the held input and every step that waits. A requested save stays.
    pub(super) fn release_waiting(&mut self) {
        self.drop_held_input();
        // The discarded buffers stay modified, so no old text shows as saved.
        self.files.discards.clear();
        let formatted = self.save_behind_format().map(|(buffer, _)| buffer);
        for write in &mut self.files.waiting.writes {
            without_quit(write);
        }
        if let Some(BlockingFile::CloseSave { buffer, step, .. }) =
            self.files.waiting.blocking.take()
        {
            let step = match step {
                // The format that stops now serves this save too.
                SaveStep::Format(intent) if formatted == Some(buffer) => {
                    SaveStep::Write(FormatBeforeSave::Stopped, SaveGoal::Own(intent))
                }
                step => step,
            };
            self.files.waiting.writes.push_back(WaitingWrite::Buffer {
                buffer,
                step,
                run: None,
            });
        }
    }

    /// Ends the format before a save. The save then writes the unformatted
    /// text and keeps its following step, as in Neovim.
    fn stop_format(&mut self) -> Redraw {
        if let Some(pending) = self.language.take_format() {
            self.stopped_work.push(StoppedWork::Format);
            return self.finish_format(
                pending.buffer,
                pending.save,
                pending.name,
                FormatBeforeSave::Stopped,
            );
        }
        // A server formats. Its late answer finds no question and is dropped.
        let Some((buffer, save)) = self.save_behind_format() else {
            return Redraw::Skipped;
        };
        if let Some(pending) = self.language.pending.take() {
            self.withdraw_question(&pending);
        }
        self.finish_format(buffer, save, None, FormatBeforeSave::Stopped)
    }

    /// Reports whether a step or held input waits for the running save.
    fn save_is_waited_for(&self) -> bool {
        let attached = matches!(
            self.files.activity.pending(),
            Some(
                PendingFile::Save {
                    then: AfterSave::CloseWindow(_),
                    ..
                } | PendingFile::Save {
                    run: Some(SaveAllRun {
                        end: RunEnd::Quit,
                        ..
                    }),
                    ..
                }
            )
        );
        attached
            || self.files.waiting.blocking.is_some()
            || self.files.waiting.write_quits()
            || !self.files.discards.is_empty()
    }

    /// Reports whether the editor ends after the running save and what waits.
    fn quit_waits(&self) -> bool {
        let last_window = self.windows.window_count() == 1;
        let running = match self.files.activity.pending() {
            Some(PendingFile::Save {
                then, run, buffer, ..
            }) => {
                matches!(then, AfterSave::CloseWindow(window)
                    if last_window && self.windows.buffer(*window) == Some(*buffer))
                    || run.as_ref().is_some_and(|run| run.end == RunEnd::Quit)
            }
            _ => false,
        };
        let blocking = self
            .files
            .waiting
            .blocking
            .as_ref()
            .is_some_and(|operation| ends_editor(operation, last_window));
        running || blocking || self.files.waiting.write_quits()
    }

    /// Drops the steps that follow the running save. The write goes on.
    fn release_save(&mut self) -> Redraw {
        let mut saved = None;
        if let Some(PendingFile::Save {
            then,
            run,
            wait,
            buffer,
            goal,
            ..
        }) = self.files.activity.pending_mut()
        {
            *then = AfterSave::Stay;
            *wait = SaveWait::Released;
            if let Some(run) = run {
                run.end = RunEnd::Stay;
            }
            saved = Some((*buffer, goal.clone()));
        }
        self.release_waiting();
        if let Some((buffer, goal)) = saved {
            let name = self.saved_name(buffer, &goal);
            let text = format!("kvim stopped waiting; {name} is still being saved");
            self.set_message(text, MessageLevel::Warning);
        }
        Redraw::Needed
    }

    /// Returns the name of the file that one save writes.
    fn saved_name(&self, buffer: BufferId, goal: &SaveGoal) -> String {
        match goal {
            SaveGoal::Path { typed, .. } => typed.display().to_string(),
            SaveGoal::Own(_) | SaveGoal::Approved(_) => self
                .buffers
                .get(buffer)
                .map_or_else(String::new, |file| file.name().to_owned()),
        }
    }

    /// Reports whether one save of a buffer writes its current file.
    fn writes_own_file(&self, buffer: BufferId, goal: &SaveGoal) -> bool {
        match goal {
            SaveGoal::Own(_) | SaveGoal::Approved(_) => true,
            SaveGoal::Path { path, .. } => self
                .buffers
                .get(buffer)
                .and_then(|file| file.target())
                .is_none_or(|own| own.as_path() == path.absolute(&self.env.root)),
        }
    }

    /// Returns the buffers that a quit during the running save means to save,
    /// and that it cannot confirm.
    fn buffers_of_the_quit(&self) -> BTreeSet<BufferId> {
        let mut saves = BTreeSet::new();
        if let Some(PendingFile::Save {
            buffer,
            run,
            goal,
            revision,
            ..
        }) = self.files.activity.pending()
        {
            // An edit after the write started is not part of the write.
            let holds_the_text = self
                .buffers
                .get(*buffer)
                .is_some_and(|file| file.text().revision() == *revision);
            if holds_the_text && self.writes_own_file(*buffer, goal) {
                saves.insert(*buffer);
            }
            saves.extend(run.iter().flat_map(|run| run.remaining.iter().copied()));
        }
        for write in &self.files.waiting.writes {
            match write {
                WaitingWrite::Buffer { buffer, step, .. } => {
                    let own = match step {
                        SaveStep::Format(_) => true,
                        SaveStep::Write(_, goal) => self.writes_own_file(*buffer, goal),
                    };
                    if own {
                        saves.insert(*buffer);
                    }
                }
                WaitingWrite::All { .. } => {
                    saves.extend(self.buffers.ids().into_iter().filter(|&id| {
                        self.buffers
                            .get(id)
                            .is_some_and(|file| file.is_modified() && file.target().is_some())
                    }));
                }
            }
        }
        if let Some(BlockingFile::CloseSave { buffer, .. }) = &self.files.waiting.blocking {
            saves.insert(*buffer);
        }
        saves
    }

    /// Returns the modified buffer that refuses a quit during the running save,
    /// with the scope of that refusal.
    ///
    /// The notice and the quit both ask here, so the notice never promises a
    /// quit that is then refused.
    fn blocker_of_the_quit(&self, saves: &BTreeSet<BufferId>) -> Option<(BufferId, QuitScope)> {
        let (discarded, scope) = match &self.files.waiting.blocking {
            Some(BlockingFile::QuitAll {
                unsaved: UnsavedChanges::Discard,
            }) => return None,
            Some(BlockingFile::CloseWindow {
                buffer,
                unsaved: UnsavedChanges::Discard,
                ..
            }) => (Some(*buffer), QuitScope::Window),
            Some(BlockingFile::CloseWindow { .. }) => (None, QuitScope::Window),
            _ => (None, QuitScope::All),
        };
        let excluded: Vec<BufferId> = saves.iter().copied().chain(discarded).collect();
        self.quit_blocker_except(&excluded)
            .map(|blocker| (blocker, scope))
    }

    /// Ends the editor at once, while a save has no confirmed outcome (D-024).
    ///
    /// A buffer that this quit would not have saved still refuses the quit. The
    /// recovery record of each unconfirmed buffer stays.
    fn quit_without_saves(&mut self) -> Redraw {
        let saves = self.buffers_of_the_quit();
        if let Some((blocker, scope)) = self.blocker_of_the_quit(&saves) {
            let redraw = match self.files.activity.pending() {
                Some(PendingFile::TreeChange { .. }) => self.release_tree_change(),
                _ => self.release_save(),
            };
            self.refuse_quit(blocker, scope);
            return redraw;
        }
        let mut unsaved = saves;
        if let Some(PendingFile::Save { buffer, .. }) = self.files.activity.pending() {
            // The running write has no confirmed outcome in any case.
            unsaved.insert(*buffer);
        }
        self.files.unconfirmed = self.outstanding_writes();
        // The write may or may not commit, so the host must look at the file.
        if let Some(PendingFile::Save { buffer, .. }) = self.files.activity.pending() {
            let path = self
                .buffers
                .get(*buffer)
                .and_then(|file| file.target())
                .map(FileTarget::location);
            let slot = self.files.activity.take_slot();
            match path {
                Some(path) => self.publish_save_reconciliation(slot, path),
                None => self.release_slot(slot),
            }
        }
        self.abandon_tree_change();
        self.files.activity.end();
        self.files.waiting = Default::default();
        self.files.discards.clear();
        self.drop_held_input();
        self.stopped_work.push(StoppedWork::File);
        self.close_editor_keeping(&unsaved);
        self.note_request(InputRequest::CloseRequested);
        Redraw::Needed
    }

    /// Returns every requested save and tree change that has not finished.
    ///
    /// The immediate quit and the shutdown of a host both ask here. A buffer
    /// whose save the user never requested is not in the list.
    fn outstanding_writes(&self) -> Vec<UnconfirmedWrite> {
        let (running, waiting) = self.outstanding_changes();
        let saves = self
            .outstanding_saves()
            .into_iter()
            .map(|save| UnconfirmedWrite(Unconfirmed::Save(save)));
        running.into_iter().chain(saves).chain(waiting).collect()
    }

    fn outstanding_saves(&self) -> Vec<UnconfirmedSave> {
        let mut saves = Vec::new();
        // The running write, unless its request still waits for the driver.
        let running = match self.files.activity.pending() {
            Some(PendingFile::Save {
                buffer,
                goal,
                notice,
                revision,
                ..
            }) if !self.files.activity.is_queued() => Some((*buffer, goal, notice, *revision)),
            _ => None,
        };
        let holding = running.and_then(|(buffer, goal, notice, revision)| {
            let file = self.buffers.get(buffer)?;
            (file.text().revision() == revision && self.other_path(buffer, goal).is_none())
                .then(|| (buffer, notice.clone()))
        });
        if let Some((buffer, goal, notice, _)) = running
            && let Some(file) = self.buffers.get(buffer)
            && let Some(path) = self
                .other_path(buffer, goal)
                .or_else(|| file.path().map(PathBuf::from))
        {
            saves.push(UnconfirmedSave {
                path,
                running: Some(notice.clone()),
                waits: false,
                own: false,
                holding: None,
                recoverable: file.is_modified() && self.keeps_recovery_record(buffer),
            });
        }
        for (buffer, goal_path) in self.waiting_saves() {
            let Some(file) = self.buffers.get(buffer) else {
                continue;
            };
            let own = goal_path.is_none();
            // An unchanged buffer loses nothing when its own file is not written.
            if own && !file.is_modified() {
                continue;
            }
            let Some(path) = goal_path.or_else(|| file.path().map(PathBuf::from)) else {
                continue;
            };
            let holding = holding
                .as_ref()
                .filter(|(holder, _)| *holder == buffer)
                .map(|(_, notice)| notice.clone());
            let recoverable = file.is_modified() && self.keeps_recovery_record(buffer);
            match saves
                .iter_mut()
                .find(|save: &&mut UnconfirmedSave| save.path == path)
            {
                Some(save) => {
                    save.waits = true;
                    save.own = own;
                    save.holding = holding;
                }
                None => saves.push(UnconfirmedSave {
                    path,
                    running: None,
                    waits: true,
                    own,
                    holding,
                    recoverable,
                }),
            }
        }
        saves
    }

    /// Returns the buffer of each requested save that never started, with the
    /// path that it names beside the file of its buffer.
    fn waiting_saves(&self) -> Vec<(BufferId, Option<PathBuf>)> {
        let mut saves = Vec::new();
        let rest = |run: &SaveAllRun| {
            run.remaining
                .iter()
                .map(|&buffer| (buffer, None))
                .collect::<Vec<_>>()
        };
        if let Some(PendingFile::Save {
            buffer, goal, run, ..
        }) = self.files.activity.pending()
        {
            if self.files.activity.is_queued() {
                saves.push((*buffer, self.other_path(*buffer, goal)));
            }
            saves.extend(run.iter().flat_map(rest));
        }
        if let Some((buffer, _)) = self.save_behind_format() {
            let named = self
                .language
                .format_name()
                .map(|name| name.path.absolute(&self.env.root));
            saves.push((buffer, named));
        }
        if let Some(OpenQuestion::Confirm(confirmation)) = &self.confirmation.open
            && let ConfirmedAction::OverwriteChanged { buffer, run, .. } = &confirmation.action
        {
            saves.push((*buffer, None));
            saves.extend(run.iter().flat_map(rest));
        }
        for write in &self.files.waiting.writes {
            match write {
                WaitingWrite::Buffer { buffer, step, run } => {
                    saves.push((*buffer, self.step_path(*buffer, step)));
                    saves.extend(run.iter().flat_map(rest));
                }
                WaitingWrite::All { .. } => saves.extend(
                    self.buffers
                        .ids()
                        .into_iter()
                        .filter(|&id| {
                            self.buffers
                                .get(id)
                                .is_some_and(|file| file.target().is_some())
                        })
                        .map(|id| (id, None)),
                ),
            }
        }
        if let Some(BlockingFile::CloseSave { buffer, step, .. }) = &self.files.waiting.blocking {
            saves.push((*buffer, self.step_path(*buffer, step)));
        }
        saves
    }

    /// Returns the path of one save that does not write the file of its buffer.
    fn other_path(&self, buffer: BufferId, goal: &SaveGoal) -> Option<PathBuf> {
        let SaveGoal::Path { path, .. } = goal else {
            return None;
        };
        let own = self.buffers.get(buffer).and_then(|file| file.target());
        let path = path.absolute(&self.env.root);
        (own.map(FileTarget::as_path) != Some(path.as_path())).then_some(path)
    }

    fn step_path(&self, buffer: BufferId, step: &SaveStep) -> Option<PathBuf> {
        match step {
            SaveStep::Format(_) => None,
            SaveStep::Write(_, goal) => self.other_path(buffer, goal),
        }
    }

    /// Takes the writes that are not confirmed.
    ///
    /// The list holds the saves and tree changes that `Ctrl-C` gave up at a
    /// quit, and every requested one that has not finished. A host calls this
    /// once, right before it consumes the editor, and reads each
    /// [`UnconfirmedWrite::report`] after its last wait.
    #[must_use]
    pub fn take_unconfirmed_writes(&mut self) -> Vec<UnconfirmedWrite> {
        let mut writes = mem::take(&mut self.files.unconfirmed);
        writes.extend(self.outstanding_writes());
        writes
    }

    /// Gives up the running open, reload, or check, and what waits for it.
    ///
    /// A save that waited behind it starts now, because the operation was the
    /// only obstacle.
    fn stop_file_work(&mut self) -> Redraw {
        let what = match self.files.activity.pending() {
            Some(PendingFile::Reload {
                origin: ReloadOrigin::Watch,
                ..
            }) => "checking the open files".to_owned(),
            Some(PendingFile::Reload { .. } | PendingFile::SourceChangeReload { .. }) => {
                format!("reading {}", self.files.subject)
            }
            _ => format!("opening {}", self.files.subject),
        };
        self.drop_held_input();
        // The operations that only open, read, close, or quit are dropped.
        self.files.waiting.blocking = self
            .files
            .waiting
            .blocking
            .take()
            .filter(|operation| matches!(operation, BlockingFile::CloseSave { .. }));
        self.files.discards.clear();
        // A check that does not end would start again at once. The next change
        // of the workspace asks for it again.
        self.files.reload_due = false;
        self.stopped_work.push(StoppedWork::File);
        let _ = self.abandon_file_request(FileRequestFailure::Cancelled);
        self.set_message(format!("stopped {what}"), MessageLevel::Info);
        Redraw::Needed
    }

    /// Takes the jobs that the driver must give up.
    pub(crate) fn take_stopped_work(&mut self) -> Vec<StoppedWork> {
        mem::take(&mut self.stopped_work)
    }

    /// Returns what the user waits for, as the notice names it.
    fn waiting_notice(&self) -> Option<String> {
        if self.confirmation.open.is_some() {
            return None;
        }
        let name = |buffer: BufferId| {
            self.buffers
                .get(buffer)
                .map_or_else(String::new, |file| file.name().to_owned())
        };
        let holds = self.holds_the_user();
        // A notice names `Ctrl-C` only while the key stops that work.
        let stops = self.stops_background_work(holds);
        if let Some((buffer, _)) = self.save_behind_format() {
            let text = format!("formatting {}", name(buffer));
            return Some(if stops {
                format!("{text}; Ctrl-C saves without the format")
            } else {
                text
            });
        }
        if self.paste_reads_the_clipboard() {
            return Some("reading the clipboard; Ctrl-C stops waiting".to_owned());
        }
        if self.copy_writes_the_clipboard() {
            let text = "writing the clipboard";
            return Some(if stops {
                format!("{text}; Ctrl-C stops waiting")
            } else {
                text.to_owned()
            });
        }
        if self.host_probe_waits() {
            let text = "the host report is running";
            return Some(if stops {
                format!("{text}; Ctrl-C stops waiting")
            } else {
                text.to_owned()
            });
        }
        self.file_notice(holds, stops)
            .or_else(|| self.question_notice(stops && !holds))
    }

    /// Returns the notice of the file work that the user waits for.
    fn file_notice(&self, holds: bool, stops: bool) -> Option<String> {
        let what = match self.files.activity.pending()? {
            PendingFile::TreeChange { kind, name, .. } => {
                let what = format!("{} {name}", kind.progressive());
                if !holds {
                    return self.write_waits().then(|| format!("still {what}"));
                }
                let quits = self.quit_waits()
                    && self
                        .blocker_of_the_quit(&self.buffers_of_the_quit())
                        .is_none();
                let effect = if quits {
                    "quits without waiting"
                } else {
                    "stops waiting"
                };
                return Some(format!("{what}; Ctrl-C {effect}"));
            }
            PendingFile::Save {
                buffer, goal, wait, ..
            } => {
                let name = self.saved_name(*buffer, goal);
                if self.save_is_waited_for() {
                    let quits = self.quit_waits()
                        && self
                            .blocker_of_the_quit(&self.buffers_of_the_quit())
                            .is_none();
                    let effect = if quits {
                        "quits without waiting"
                    } else {
                        "stops waiting"
                    };
                    return Some(format!("saving {name}; Ctrl-C {effect}"));
                }
                // After `Ctrl-C` released the save, its own report stands
                // until a later write waits behind it.
                return (*wait == SaveWait::Attached || self.write_waits())
                    .then(|| format!("still saving {name}"));
            }
            _ if !holds && !self.write_waits() => return None,
            PendingFile::Reload {
                origin: ReloadOrigin::Watch,
                ..
            } => "checking the open files".to_owned(),
            PendingFile::Reload { .. } | PendingFile::SourceChangeReload { .. } => {
                format!("reading {}", self.files.subject)
            }
            PendingFile::Open { .. }
            | PendingFile::InitialOpen { .. }
            | PendingFile::SourceChangeOpen { .. }
            | PendingFile::SourcePresentation(_) => format!("opening {}", self.files.subject),
        };
        Some(if stops {
            format!("{what}; Ctrl-C stops waiting")
        } else {
            what
        })
    }

    /// Shows or removes the notice of a wait, after one transition.
    ///
    /// The session reads no clock, so the wait counts from the elapsed time of
    /// the host.
    pub(crate) fn refresh_wait(&mut self) -> Redraw {
        self.drop_obsolete_question();
        let findings = self.refresh_older_findings();
        self.refresh_wait_notice().or(findings)
    }

    fn refresh_wait_notice(&mut self) -> Redraw {
        let Some(text) = self.waiting_notice() else {
            self.wait = None;
            if self
                .out
                .messages
                .message
                .as_ref()
                .is_some_and(Message::is_wait_notice)
            {
                self.out.messages.message = None;
                self.note_redraw(Redraw::Needed);
                return Redraw::Needed;
            }
            return Redraw::Skipped;
        };
        let now = self.out.clock;
        let wait = self.wait.get_or_insert(Wait {
            since: now,
            noticed: None,
        });
        if now.saturating_sub(wait.since) < WAIT_NOTICE_DELAY
            || wait.noticed.as_ref() == Some(&text)
        {
            return Redraw::Skipped;
        }
        wait.noticed = Some(text.clone());
        // An error that the user has not answered with a key stays.
        if self
            .out
            .messages
            .message
            .as_ref()
            .is_some_and(Message::is_unread)
        {
            return Redraw::Skipped;
        }
        self.set_message(text, MessageLevel::Info);
        if let Some(message) = &mut self.out.messages.message {
            message.wait_notice = true;
        }
        self.note_redraw(Redraw::Needed);
        Redraw::Needed
    }

    /// Returns the time at which the notice of the running wait appears.
    pub(super) fn wait_deadline(&self) -> Option<Duration> {
        self.wait
            .as_ref()
            .filter(|wait| wait.noticed.is_none())
            .map(|wait| wait.since.saturating_add(WAIT_NOTICE_DELAY))
    }

    /// Records that the user pressed a key over the shown message.
    pub(super) fn read_message(&mut self) {
        if let Some(message) = &mut self.out.messages.message {
            message.unread = false;
        }
    }
}

/// Reports whether one waiting operation ends the editor.
fn ends_editor(operation: &BlockingFile, last_window: bool) -> bool {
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
fn without_quit(write: &mut WaitingWrite) {
    match write {
        WaitingWrite::All { end, .. }
        | WaitingWrite::Buffer {
            run: Some(SaveAllRun { end, .. }),
            ..
        } => *end = RunEnd::Stay,
        WaitingWrite::Buffer { run: None, .. } => {}
    }
}

#[cfg(test)]
#[path = "waiting_tests.rs"]
mod tests;
