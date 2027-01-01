//! Construction of one [`Session`] and its builder methods.

use super::*;

impl Session {
    /// Creates a session that shows one empty scratch buffer.
    ///
    /// The workspace root is the capability and directory that the file tree
    /// shows. The caller resolves it once, because the session performs no
    /// filesystem work. See `docs/files.md`.
    ///
    /// # Panics
    ///
    /// Panics when the hardcoded first-release binding table is invalid. This
    /// is a cold-path bootstrap check, so an invalid table must fail at start.
    #[must_use]
    pub fn new(area: Rect, settings: EditorSettings, root: Arc<WorktreeRoot>) -> Self {
        Self::new_with_registry_and_presentation(
            area,
            settings,
            root,
            Registry::first_release(),
            EditorPresentation::default(),
        )
    }

    /// Creates a session with one caller-selected validated registry.
    #[doc(hidden)]
    #[must_use]
    pub fn new_with_registry(
        area: Rect,
        settings: EditorSettings,
        root: Arc<WorktreeRoot>,
        registry: Registry,
    ) -> Self {
        Self::new_with_registry_and_presentation(
            area,
            settings,
            root,
            registry,
            EditorPresentation::default(),
        )
    }

    /// Creates a session with one realized fixed presentation.
    #[doc(hidden)]
    #[must_use]
    pub fn new_with_registry_and_presentation(
        area: Rect,
        settings: EditorSettings,
        root: Arc<WorktreeRoot>,
        registry: Registry,
        presentation: EditorPresentation,
    ) -> Self {
        let (buffers, active) = Buffers::new(FileBuffer::scratch());
        let instance = EditorInstanceId::allocate();
        let mut session = Self {
            out: Sinks::new(instance, presentation.which_key_embedded()),
            env: Env {
                instance,
                access: EditorAccess::ReadWrite,
                area,
                presentation,
                settings,
                theme: Theme::new(),
                root: Arc::clone(&root),
                variables: no_variable,
                home_directory: None,
            },
            buffers,
            follow: FocusFollow::new(active),
            recent: {
                let mut recent = RecentBuffers::default();
                recent.touch(active);
                recent
            },
            files: FileOps::default(),
            language_wait: LanguageWait::default(),
            stopped_work: Vec::new(),
            windows: Windows::new(
                active,
                shell_areas(area, presentation).body,
                settings.windows,
            ),
            sidebar: SidebarState::new(Arc::clone(&root)),
            picker: PickerSlot::default(),
            editing: EditingState::new(),
            registers: Registers::default(),
            clipboard: ClipboardState::default(),
            hold: InputHold::default(),
            far: FarCommands::default(),
            large: LargeFiles::default(),
            whole_text: WholeText::default(),
            host_texts: HostTexts::default(),
            resolver: Resolver::new(registry, settings.input),
            analysis: AnalysisState::new(),
            recovery: RecoveryState::default(),
            language: LanguageState::default(),
            source: SourceView::new(),
            commit: CommitMarks::default(),
            incoming: IncomingChanges::default(),
            change_list: ChangeList::default(),
            follow_window: FollowWindow::default(),
            search: SearchState::default(),
            prompt: PromptState::default(),
            confirmation: Confirmations::default(),
            host: HostCommandLine::new(),
            pointer: PointerState::default(),
            run: RunState::Running,
        };
        session.reconcile_viewports(None);
        session
    }

    #[must_use]
    pub(crate) fn with_state_directory(mut self, directory: PathBuf) -> Self {
        self.recovery.state_directory = Some(directory);
        self
    }

    /// Sets the lookup that a `$NAME` in a typed path reads.
    #[must_use]
    pub(crate) fn with_variables(mut self, variables: fn(&str) -> Option<OsString>) -> Self {
        self.env.variables = variables;
        self
    }

    /// Names the home directory that the sidebar header shortens to `~`, and
    /// that a `~` in a typed path names.
    #[must_use]
    pub(crate) fn with_home_directory(mut self, directory: PathBuf) -> Self {
        self.env.home_directory = Some(directory.clone());
        self.sidebar.tree.set_home(directory);
        self
    }

    /// Grants what this editor may reach of the system clipboard.
    ///
    /// [`ClipboardAccess::System`] performs the platform selection once, here,
    /// because it reads the target platform and the executable search path. A
    /// session without this call keeps [`ClipboardAccess::None`] and reaches no
    /// clipboard command at all, which keeps every test free from the host
    /// clipboard. See `docs/clipboard.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{ClipboardAccess, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_clipboard(ClipboardAccess::System);
    /// assert_eq!(session.clipboard_access(), ClipboardAccess::System);
    /// ```
    #[must_use]
    pub fn with_clipboard(mut self, access: ClipboardAccess) -> Self {
        self.clipboard.system = access.realize();
        self.clipboard.access = access;
        self
    }

    /// Sets whether construction keeps the initial Git status request.
    ///
    /// This is an internal adapter seam for a facade that makes Git an
    /// explicit optional capability. The compatibility constructor keeps its
    /// existing enabled behavior.
    #[doc(hidden)]
    #[must_use]
    pub fn with_git_status(mut self, enabled: bool) -> Self {
        if !enabled {
            self.sidebar.tree.disable_git_status();
        }
        self
    }

    /// Injects one explicit clipboard boundary.
    ///
    /// The tests of this crate drive the deferred boundary without a platform
    /// command, so no test reaches the host clipboard.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_session_clipboard(
        mut self,
        clipboard: crate::clipboard::SessionClipboard,
    ) -> Self {
        self.clipboard.system = clipboard;
        self
    }

    /// Grants the access that the host decided for this editor.
    ///
    /// [`EditorAccess::ViewOnly`] refuses every text change, every save, every
    /// format, and every workspace mutation. The default is
    /// [`EditorAccess::ReadWrite`], which keeps the standalone behavior. See
    /// `docs/embedding.md`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ratatui::layout::Rect;
    ///
    /// use kvim_settings::EditorSettings;
    /// use kvim_tui::__private::{EditorAccess, Session};
    ///
    /// let root = std::sync::Arc::new(
    ///     kvim_path::WorktreeRoot::open(
    ///         std::env::current_dir().expect("the process holds a working directory"),
    ///     )
    ///     .expect("the working directory is a worktree"),
    /// );
    /// let session = Session::new(Rect::new(0, 0, 80, 24), EditorSettings::default(), root)
    ///     .with_access(EditorAccess::ViewOnly);
    /// assert_eq!(session.access(), EditorAccess::ViewOnly);
    /// ```
    #[must_use]
    pub fn with_access(mut self, access: EditorAccess) -> Self {
        self.env.access = access;
        self
    }

    /// Selects whether this session derives and paints its private which-key overlay.
    #[doc(hidden)]
    #[must_use]
    pub fn with_embedded_which_key(mut self, embedded: bool) -> Self {
        self.out.messages.which_key.set_embedded(embedded);
        self
    }
}
