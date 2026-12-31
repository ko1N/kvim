//! The ownership of the presentation surfaces of one embedded editor.

/// Who owns one selected presentation surface.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SurfaceOwnership {
    /// Kvim renders the surface inside its accepted rectangle.
    #[default]
    Embedded,
    /// The host renders the surface from semantic state.
    HostOwned,
}

/// Fixed presentation ownership realized before session construction.
///
/// The default embeds every surface. Each setter hands one surface to its
/// owner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EditorPresentation {
    command_line: SurfaceOwnership,
    statusline: SurfaceOwnership,
    which_key: SurfaceOwnership,
    file_sidebar: SurfaceOwnership,
    recovery_question: SurfaceOwnership,
}

impl EditorPresentation {
    /// Selects the owner of the command line.
    #[must_use]
    pub const fn command_line(mut self, owner: SurfaceOwnership) -> Self {
        self.command_line = owner;
        self
    }

    /// Selects the owner of the statusline.
    #[must_use]
    pub const fn statusline(mut self, owner: SurfaceOwnership) -> Self {
        self.statusline = owner;
        self
    }

    /// Selects the owner of the which-key overlay.
    #[must_use]
    pub const fn which_key(mut self, owner: SurfaceOwnership) -> Self {
        self.which_key = owner;
        self
    }

    /// Selects the owner of the file sidebar.
    #[must_use]
    pub const fn file_sidebar(mut self, owner: SurfaceOwnership) -> Self {
        self.file_sidebar = owner;
        self
    }

    /// Selects who asks about crash-recovery records. A host that asks itself
    /// receives the candidates instead.
    #[must_use]
    pub const fn recovery_question(mut self, owner: SurfaceOwnership) -> Self {
        self.recovery_question = owner;
        self
    }

    pub(crate) const fn command_line_embedded(self) -> bool {
        matches!(self.command_line, SurfaceOwnership::Embedded)
    }

    pub(crate) const fn statusline_embedded(self) -> bool {
        matches!(self.statusline, SurfaceOwnership::Embedded)
    }

    pub(crate) const fn which_key_embedded(self) -> bool {
        matches!(self.which_key, SurfaceOwnership::Embedded)
    }

    pub(crate) const fn file_sidebar_embedded(self) -> bool {
        matches!(self.file_sidebar, SurfaceOwnership::Embedded)
    }

    pub(crate) const fn recovery_question_embedded(self) -> bool {
        matches!(self.recovery_question, SurfaceOwnership::Embedded)
    }
}
