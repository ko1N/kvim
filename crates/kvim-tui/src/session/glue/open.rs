//! The `impl Session` part of open (D-039).
//!
//! The functions of this file need the coordinator: the buffers, the windows,
//! the editing state, the language state, or the recovery lanes next to the
//! file state. The types live in `file_ops/open.rs`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use kvim_core::BufferRevision;
use kvim_language::{LanguageFormatter, LanguageServerId, WholeTextService};
use kvim_path::WorktreeRelativePath;
use kvim_ui::WindowId;
use kvim_workspace::{
    BufferId, FileBuffer, FilePath, FileRequest, FileTarget, LoadProgress, OpenRequest, OpenedFile,
    SCRATCH_BUFFER_NAME,
};

use crate::language::{LanguageRoute, PendingPosition, formatter};
use crate::session::Session;
use crate::session::command_line::PathSyntax;
use crate::session::file_ops::open::FileReach;
use crate::session::file_ops::{BlockingFile, OpenTarget, PendingFile};
use crate::session::held_input::HeldInput;
use crate::session::messages::MessageLevel;
use crate::session::messages::{failure_text, file_counts};
use crate::session::types::Redraw;

impl Session {
    /// Sets which files the file commands reach.
    #[must_use]
    pub fn with_file_reach(mut self, reach: FileReach) -> Self {
        self.files.reach = reach;
        self
    }

    /// Returns the request path of one typed path, or the reason why the border
    /// of the editor refuses it.
    pub(in crate::session) fn file_path(&self, typed: &Path) -> Result<FilePath, String> {
        if self.files.reach == FileReach::AnyPath {
            return Ok(FilePath::Named(typed.to_path_buf()));
        }
        let relative = if typed.is_absolute() {
            typed.strip_prefix(self.env.root.as_path())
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
        match self.files.reach {
            FileReach::Workspace => FilePath::Contained(path),
            FileReach::AnyPath => FilePath::Named(path.as_path().to_path_buf()),
        }
    }

    /// Returns the path of the document that a language server holds for one
    /// buffer. A buffer without a file has none. A file outside the root has
    /// one only after a definition answer named it.
    pub(in crate::session) fn document_path(&self, buffer: BufferId) -> Option<PathBuf> {
        let file = self.buffers.get(buffer)?;
        // A language server needs the complete text in one message, so a
        // buffer above the threshold has none (`docs/large-files.md`).
        if self
            .whole_text_refusal(file.text(), WholeTextService::LanguageServer)
            .is_some()
        {
            return None;
        }
        self.served_path(buffer)
    }

    /// Returns the path of the document of one buffer, whatever its size.
    ///
    /// The close of a document that a growth took above the threshold needs
    /// it, because [`Self::document_path`] no longer names that document.
    pub(in crate::session) fn served_path(&self, buffer: BufferId) -> Option<PathBuf> {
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
    pub(in crate::session) fn formatter_directory(&self, target: &FileTarget) -> PathBuf {
        let outside = target.contained().is_none();
        match target.as_path().parent() {
            Some(parent) if outside => parent.to_path_buf(),
            _ => self.env.root.as_path().to_path_buf(),
        }
    }

    /// Returns the formatter that can serve one buffer.
    ///
    /// A formatting server holds a document of a file outside the root only
    /// after a jump into it, so an external formatter alone serves each other
    /// such file.
    pub(in crate::session) fn buffer_formatter(
        &self,
        buffer: BufferId,
    ) -> Option<LanguageFormatter> {
        let target = self.buffers.get(buffer)?.target();
        let found = formatter(self.analysis.languages, target.map(FileTarget::as_path))?;
        let unserved = target.is_some() && self.document_path(buffer).is_none();
        match found {
            LanguageFormatter::Server(_) if unserved => None,
            found => Some(found),
        }
    }
}

impl Session {
    /// Opens one file of this worktree.
    ///
    /// The path is relative to the root that the host supplied, so the editor
    /// reaches no file outside that root. The open leaves the editor as one
    /// file request, because the editor reads no file itself. See
    /// `docs/embedding.md` and `docs/files.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_path::WorktreeRelativePath;
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::Session;
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    /// let path = WorktreeRelativePath::new("Cargo.toml").expect("the path is contained");
    /// let _ = session.open(path);
    ///
    /// // The host hands the request to its bounded worker service.
    /// let request = session.take_file_request().expect("the open needs one file read");
    /// session.apply_file_result(request.run());
    /// assert_eq!(session.buffers().len(), 2);
    /// ```
    #[must_use]
    pub fn open(&mut self, path: WorktreeRelativePath) -> Redraw {
        if self.holds_input() {
            return self.hold_input(HeldInput::Open(self.reached_path(path)));
        }
        let path = self.reached_path(path);
        self.open_now(path, None)
    }

    /// Opens one path in the focused window, without a wait behind a paste.
    ///
    /// Every caller inside the editor uses this, because its input already
    /// passed [`Session::holds_input`] or it answers background work.
    pub(in crate::session) fn open_now(
        &mut self,
        path: FilePath,
        position: Option<PendingPosition>,
    ) -> Redraw {
        let window = self.windows.focused_window();
        self.start_open(
            path,
            OpenTarget::Window {
                window,
                position,
                typed: None,
            },
        )
    }

    /// Opens the standalone startup file beside the construction scratch.
    ///
    /// This internal seam removes that scratch after a successful load only if
    /// no text change reached it while the file was loading.
    #[doc(hidden)]
    #[must_use]
    pub fn open_initial(&mut self, path: WorktreeRelativePath) -> Redraw {
        let scratch = self.active();
        let pristine = self.buffers.len() == 1
            && self.active_buffer().name() == SCRATCH_BUFFER_NAME
            && self.active_buffer().path().is_none()
            && !self.active_buffer().is_modified();
        if !pristine {
            return self.open(path);
        }
        let revision = self.active_buffer().text().revision();
        let path = self.reached_path(path);
        self.start_open(path, OpenTarget::Startup { scratch, revision })
    }

    pub(in crate::session) fn start_open(&mut self, path: FilePath, target: OpenTarget) -> Redraw {
        let display_path = path.absolute(&self.env.root);
        if let Some(id) = self.buffers.find_path(&display_path) {
            let redraw = match target {
                OpenTarget::Window {
                    window,
                    position,
                    typed,
                } => {
                    let shown = self.show_loaded(window, id, position);
                    // The closed prompt of `:e` leaves its text on the message
                    // line until a frame paints over it.
                    if typed.is_some() {
                        shown.or(Redraw::Needed)
                    } else {
                        shown
                    }
                }
                OpenTarget::Startup { .. } => self.switch_to(id),
            };
            self.note_redraw(redraw);
            return redraw;
        }
        if self.files.activity.is_busy() {
            return self.wait_blocking(BlockingFile::Open { path, target });
        }
        let pending = match target {
            OpenTarget::Window {
                window,
                position,
                typed,
            } => PendingFile::Open {
                window,
                position,
                typed,
            },
            OpenTarget::Startup { scratch, revision } => {
                PendingFile::InitialOpen { scratch, revision }
            }
        };
        let files = self.env.settings.files;
        let redraw = self.start_file_request(
            FileRequest::Open(OpenRequest {
                root: Arc::clone(&self.env.root),
                path,
                files,
                state_directory: self.recovery.state_directory.clone(),
                recovery: self.recovery_lookup(),
                progress: LoadProgress::default(),
            }),
            pending,
        );
        self.note_redraw(redraw);
        redraw
    }

    /// Opens one host path in the focused window.
    ///
    /// The command line and the standalone start argument both name a path
    /// that a user typed, so this boundary turns that path into one contained
    /// path and hands it to [`Session::open`]. A path outside the worktree
    /// root reports its refusal and opens nothing.
    ///
    /// A host that already holds one validated [`WorktreeRelativePath`] calls
    /// [`Session::open`] instead, because that path needs no repair.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::PathBuf;
    ///
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{Redraw, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let mut session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root);
    ///
    /// // A path above the worktree root opens nothing and reports its refusal.
    /// assert_eq!(session.open_path(PathBuf::from("../outside.rs")), Redraw::Needed);
    /// assert!(session.message().is_some());
    /// ```
    pub fn open_path(&mut self, path: PathBuf) -> Redraw {
        match self.requested_path(&path) {
            Ok(path) if self.holds_input() => self.hold_input(HeldInput::Open(path)),
            Ok(path) => self.open_now(path, None),
            Err(redraw) => redraw,
        }
    }

    /// Turns one path into a request path, or reports the refusal.
    pub(in crate::session) fn requested_path(&mut self, path: &Path) -> Result<FilePath, Redraw> {
        self.file_path(path)
            .map_err(|error| self.refuse_open(path, &error))
    }

    /// Opens the path of `:e`. Every message names it as the user typed it.
    pub(in crate::session) fn open_typed(&mut self, typed: PathBuf, syntax: PathSyntax) -> Redraw {
        let expanded = match self.command_path(syntax, &typed, "open") {
            Ok(path) => path,
            Err(redraw) => return redraw,
        };
        let path = match self.file_path(&expanded) {
            Ok(path) => path,
            Err(error) => return self.refuse_open(&typed, &error),
        };
        let window = self.windows.focused_window();
        self.start_open(
            path,
            OpenTarget::Window {
                window,
                position: None,
                typed: Some(typed),
            },
        )
    }

    fn refuse_open(&mut self, shown: &Path, error: &str) -> Redraw {
        self.set_message(
            failure_text("open", error, &self.shown_path(shown)),
            MessageLevel::Error,
        );
        Redraw::Needed
    }

    /// Publishes one loaded buffer into the window that asked for it.
    ///
    /// The focus can move while the file loads. The window that asked then
    /// shows the file, and the focus stays. A window that is gone shows
    /// nothing, so the file loads as a hidden buffer.
    pub(in crate::session) fn publish_open(
        &mut self,
        file: OpenedFile,
        window: WindowId,
        position: Option<PendingPosition>,
    ) -> Redraw {
        let OpenedFile {
            target,
            text,
            identity,
            recovery,
            large,
        } = file;
        // Two spellings of one path reach the same file, so the completed load
        // returns the buffer that already owns it.
        if let Some(existing) = self.buffers.find_target(&target) {
            self.discard_open_recovery(recovery, target.as_path().to_path_buf());
            return self
                .show_loaded(window, existing, position)
                .or(Redraw::Needed);
        }
        let name = target.as_path().display().to_string();
        let (lines, bytes) = file_counts(&text);
        let path = target.as_path().to_path_buf();
        let loaded = FileBuffer::loaded(text, target, identity);
        let Some(id) = self.buffers.insert(loaded) else {
            self.discard_open_recovery(recovery, path);
            self.set_message(
                "the editor cannot issue another buffer identity",
                MessageLevel::Error,
            );
            return Redraw::Needed;
        };
        // A server of this language that failed or was missing starts again
        // now, as Neovim starts a server when a file loads (D-007).
        if let Some(path) = self.document_path(id) {
            self.language.start_servers(path);
        }
        // The language services learn about the buffer through one open that
        // carries its exact text and version.
        self.language.mark_resync(id);
        let recovery_message = self.publish_recovery(id, recovery);
        if let Some(large) = large {
            self.adopt_large_file(id, &name, *large);
        } else if !recovery_message {
            self.set_message(format!("\"{name}\" {lines}L, {bytes}B"), MessageLevel::Info);
        }
        self.show_loaded(window, id, position).or(Redraw::Needed)
    }

    /// Shows one loaded buffer in the named window, and moves the cursor of the
    /// focused window to the jump target of that open.
    pub(in crate::session) fn show_loaded(
        &mut self,
        window: WindowId,
        buffer: BufferId,
        position: Option<PendingPosition>,
    ) -> Redraw {
        if let Some(PendingPosition::Definition { origin, server, .. }) = position {
            self.serve_jump_target(buffer, origin, server);
        }
        if window == self.windows.focused_window() {
            let shown = self.switch_to(buffer);
            return position.map_or(shown, |position| self.move_to_target(position).or(shown));
        }
        if self.windows.buffer(window).is_none() || self.windows.buffer(window) == Some(buffer) {
            return Redraw::Skipped;
        }
        // The jump of an unfocused window is dropped, because its asker left.
        self.windows.set_buffer(window, buffer);
        self.restart_window_view(window);
        self.recent.touch(buffer);
        self.reconcile_viewports(None);
        Redraw::Needed
    }

    /// Removes the unchanged construction scratch after the startup file loads.
    pub(in crate::session) fn remove_initial_scratch(
        &mut self,
        scratch: BufferId,
        revision: BufferRevision,
        loaded: BufferId,
    ) -> Redraw {
        let unchanged = self.buffers.get(scratch).is_some_and(|buffer| {
            buffer.name() == SCRATCH_BUFFER_NAME
                && buffer.path().is_none()
                && !buffer.is_modified()
                && buffer.text().revision() == revision
        });
        // A paste that waits for the clipboard lands in the buffer of its key,
        // so that scratch stays, exactly as an edited one does.
        if !unchanged || self.paste_targets(scratch) || scratch == loaded || self.active() != loaded
        {
            return Redraw::Skipped;
        }
        debug_assert_eq!(
            self.active(),
            loaded,
            "publishing an opened file makes its loaded buffer active"
        );
        debug_assert!(
            self.buffers.len() >= 2,
            "the loaded startup file exists before its scratch is removed"
        );
        for window in self.windows.window_ids() {
            if self.windows.buffer(window) == Some(scratch) {
                self.windows.set_buffer(window, loaded);
                self.restart_window_view(window);
            }
        }
        let removed = self.buffers.remove(scratch);
        debug_assert!(
            removed.is_some(),
            "the unchanged scratch was present when removal started"
        );
        self.recent.forget(scratch);
        self.language.forget(scratch);
        self.analysis.buffers.remove(&scratch);
        self.reconcile_viewports(None);
        Redraw::Needed
    }
}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
