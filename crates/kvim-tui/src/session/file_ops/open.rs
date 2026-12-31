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
