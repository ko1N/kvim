//! The workspace file tree: the lazy directory model and its visible rows.
//!
//! [`read_directory`] blocks and runs on the worker service only. Every
//! other function of this file is a pure transition over already loaded
//! listings, so the terminal event loop never touches the filesystem. See
//! `docs/files.md` and `docs/responsiveness.md`.
//!
//! The tree reads a directory when the user expands it, when a reveal needs it,
//! or when a refresh asks for it. [`FileTree::take_pending_read`] hands the next
//! directory to the caller, and [`FileTree::apply_listing`] applies the result.
//!
//! The tree has no entry count, no depth, and no read count of its own
//! (D-022). It holds the listings of the directories that the user or the
//! active search opened, and a collapse or the end of the search drops them.
//! One resolved directory is loaded at one path only, so a link forms no
//! cycle, and [`WorktreeRelativePath`] refuses a path that the host cannot
//! name.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;

use kvim_path::{
    WorktreeConfinementError, WorktreeDirectoryPath, WorktreeRelativePath,
    WorktreeRelativePathError, WorktreeRoot,
};
use kvim_ui::{ParentScanRow, parent_row};

/// The names that the tree hides while the hidden policy is [`HiddenPolicy::Hide`].
///
/// The list mirrors the reference editor setup. A name that starts with a full
/// stop is hidden by the same policy.
pub const HIDDEN_NAMES: [&str; 2] = [".DS_Store", "thumbs.db"];

/// The kind of one workspace entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    /// A directory, or a symbolic link whose target is a directory.
    Directory,
    /// A regular file, or any other supported non-directory entry.
    File,
}

impl EntryKind {
    /// Returns the sort rank of the kind. A directory sorts before a file.
    #[must_use]
    pub const fn order(self) -> u8 {
        match self {
            Self::Directory => 0,
            Self::File => 1,
        }
    }
}

/// Whether one entry is the named target or a symbolic link to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkKind {
    /// The entry is the target itself.
    Direct,
    /// The entry is a symbolic link.
    Symlink,
}

/// One entry of one directory listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeEntry {
    /// The file name inside its directory.
    pub name: String,
    /// The kind of the entry, or of the target of a symbolic link.
    pub kind: EntryKind,
    /// Whether the entry is a symbolic link.
    pub link: LinkKind,
}

/// Whether one directory listing holds every entry of that directory.
///
/// A listing is incomplete when the read could not name or inspect an entry,
/// for example a name that is not UTF-8.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Truncation {
    /// The listing holds every entry.
    Complete,
    /// The listing holds `shown` of `total` inspected entries.
    Truncated {
        /// The number of entries that the listing keeps.
        shown: usize,
        /// The number of entries that the read inspected.
        total: usize,
    },
}

/// One complete directory read.
#[derive(Clone, Debug)]
pub struct DirectoryListing {
    /// The directory that the read inspected.
    pub path: PathBuf,
    /// The resolved contained directory that this listing read.
    pub identity: DirectoryIdentity,
    /// The entries, ordered by kind and then by name.
    pub entries: Vec<TreeEntry>,
    /// Whether the listing holds every entry of the directory.
    pub truncation: Truncation,
}

/// The resolved identity of one directory at or below a worktree root.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DirectoryIdentity {
    /// The worktree root itself.
    Root,
    /// One resolved directory below the root.
    Relative(WorktreeRelativePath),
}

/// A rejected directory read.
#[derive(Debug, Error)]
pub enum ReadError {
    /// The target did not remain confined to its worktree root.
    #[error("the directory target is not confined to the worktree")]
    Confinement(#[from] WorktreeConfinementError),
    /// A directory entry cannot form a validated worktree-relative path.
    #[error("a directory entry is not a valid worktree-relative path")]
    InvalidPath(#[from] WorktreeRelativePathError),
    /// The path names no directory.
    #[error("the path is not a directory")]
    NotADirectory,
    /// The directory could not be read.
    #[error("the directory could not be read")]
    Read(#[source] io::Error),
    /// The directory changed while its listing was read.
    #[error("the directory was replaced while it was read")]
    Replaced,
}

/// Reads one directory into an ordered listing.
///
/// The call blocks. Run it on the worker service only. The listing holds
/// every entry, as the reference file tree does (D-022).
///
/// # Errors
///
/// Returns [`ReadError`] for a path that names no directory and for an
/// unreadable directory.
pub fn read_directory(
    root: &Arc<WorktreeRoot>,
    path: &WorktreeDirectoryPath,
) -> Result<DirectoryListing, ReadError> {
    let resolved = root.resolve_directory(path)?;
    let capability_path = resolved.path().capability_path();
    let metadata = root
        .directory()
        .metadata(capability_path)
        .map_err(ReadError::Read)?;
    if !metadata.is_dir() {
        return Err(ReadError::NotADirectory);
    }
    let identity = metadata_identity(&metadata);
    let reader = root
        .directory()
        .read_dir(capability_path)
        .map_err(ReadError::Read)?;

    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut incomplete = false;
    for entry in reader {
        total = total.saturating_add(1);
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                incomplete = true;
                continue;
            }
        };
        // A name that is not UTF-8 has no place in the tree, because every path
        // that the editor shows and stores is UTF-8 text.
        let Ok(name) = entry.file_name().into_string() else {
            incomplete = true;
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            incomplete = true;
            continue;
        };
        let link = if file_type.is_symlink() {
            LinkKind::Symlink
        } else {
            LinkKind::Direct
        };
        // A symbolic link takes the kind of its target, so an expanded link to a
        // directory shows that directory. A broken link stays a file.
        let Ok(child) = child_path(path, &name) else {
            incomplete = true;
            continue;
        };
        let linked_directory = file_type.is_symlink()
            && root
                .resolve_directory(&WorktreeDirectoryPath::Relative(child))
                .ok()
                .and_then(|resolved| {
                    root.directory()
                        .metadata(resolved.path().capability_path())
                        .ok()
                })
                .is_some_and(|metadata| metadata.is_dir());
        let kind = if file_type.is_dir() || linked_directory {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        entries.push(TreeEntry { name, kind, link });
    }

    entries.sort_by(|left, right| {
        left.kind
            .order()
            .cmp(&right.kind.order())
            .then_with(|| left.name.cmp(&right.name))
    });
    let truncation = if incomplete {
        Truncation::Truncated {
            shown: entries.len(),
            total,
        }
    } else {
        Truncation::Complete
    };
    let current = root
        .directory()
        .metadata(capability_path)
        .map_err(ReadError::Read)?;
    if metadata_identity(&current) != identity {
        return Err(ReadError::Replaced);
    }
    root.revalidate_directory(path, &resolved)?;

    Ok(DirectoryListing {
        path: path.display_path(root),
        identity: match resolved.path() {
            WorktreeDirectoryPath::Root => DirectoryIdentity::Root,
            WorktreeDirectoryPath::Relative(path) => DirectoryIdentity::Relative(path.clone()),
        },
        entries,
        truncation,
    })
}

fn child_path(
    directory: &WorktreeDirectoryPath,
    name: &str,
) -> Result<WorktreeRelativePath, WorktreeRelativePathError> {
    let path = directory.relative_path().map_or_else(
        || PathBuf::from(name),
        |directory| directory.as_path().join(name),
    );
    WorktreeRelativePath::new(path)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MetadataIdentity {
    device: u64,
    inode: u64,
}

fn metadata_identity(metadata: &cap_std::fs::Metadata) -> MetadataIdentity {
    use cap_std::fs::MetadataExt as _;

    MetadataIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

/// Whether the tree shows dotfiles and the names of [`HIDDEN_NAMES`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HiddenPolicy {
    /// Hide dotfiles and the named files. This is the default.
    Hide,
    /// Show every entry.
    Show,
}

impl HiddenPolicy {
    /// Returns the other policy.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Hide => Self::Show,
            Self::Show => Self::Hide,
        }
    }
}

/// Reports whether the hidden-entry policy keeps one name.
fn keeps(hidden: HiddenPolicy, name: &str) -> bool {
    match hidden {
        HiddenPolicy::Show => true,
        HiddenPolicy::Hide => !name.starts_with('.') && !HIDDEN_NAMES.contains(&name),
    }
}

/// The characters of one entry name that the active search matched.
///
/// The values count characters of the name, never bytes, so a renderer places
/// the highlight at one cell column of the row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NameMatch {
    /// The first matched character of the name.
    pub start: usize,
    /// The number of matched characters.
    pub len: usize,
}

/// Whether one directory row holds its children.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expansion {
    /// The directory is closed.
    Collapsed,
    /// The directory is open and its listing is loaded.
    Expanded,
    /// The directory is open and waits for its listing.
    Pending,
}

/// One row that reports about a directory instead of naming one entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Notice {
    /// The listing holds `shown` of `total` inspected entries.
    Truncated {
        /// The number of entries that the listing keeps.
        shown: usize,
        /// The number of entries that the read inspected.
        total: usize,
    },
    /// The directory could not be read.
    Unreadable,
    /// The hidden-entry policy keeps `count` entries out of the rows.
    ///
    /// The row counts an existing decision. It never changes which entries
    /// [`HiddenPolicy`] hides.
    Hidden {
        /// The number of entries that the policy hides.
        count: usize,
    },
}

/// What one visible row shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowContent {
    /// One file entry.
    File {
        /// The file name.
        name: String,
        /// Whether the entry is a symbolic link.
        link: LinkKind,
    },
    /// One directory entry.
    Directory {
        /// The directory name.
        name: String,
        /// Whether the entry is a symbolic link.
        link: LinkKind,
        /// Whether the directory shows its children.
        expansion: Expansion,
    },
    /// One report about the directory of the row. The row holds no entry.
    Notice(Notice),
}

/// One visible row of the tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeRow {
    /// The absolute path of the entry, or of the directory of a notice.
    pub path: PathBuf,
    /// The number of directories between the workspace root and the row.
    pub depth: usize,
    /// What the row shows.
    pub content: RowContent,
    /// The characters that the active search matched, or `None`.
    pub matched: Option<NameMatch>,
}

impl TreeRow {
    /// Reports whether the selection may rest on this row.
    #[must_use]
    pub const fn is_selectable(&self) -> bool {
        !matches!(self.content, RowContent::Notice(_))
    }

    /// Returns the entry name, or `None` for a notice row.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match &self.content {
            RowContent::File { name, .. } | RowContent::Directory { name, .. } => Some(name),
            RowContent::Notice(_) => None,
        }
    }

    /// Returns the kind of the entry, or `None` for a notice row.
    #[must_use]
    pub const fn kind(&self) -> Option<EntryKind> {
        match self.content {
            RowContent::File { .. } => Some(EntryKind::File),
            RowContent::Directory { .. } => Some(EntryKind::Directory),
            RowContent::Notice(_) => None,
        }
    }
}

/// Who opened one directory of the tree.
///
/// The tree records the owner before it opens anything, so the end of a search
/// closes exactly the directories that the search opened and keeps every
/// directory that the user opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Opened {
    /// The user opened the directory, or a reveal opened it for the user.
    User,
    /// The active search opened the directory to show a match below it.
    Search,
}

/// One active file-tree search.
///
/// The search removes no row. It marks the names that hold the query, and it
/// opens the directories that hold a match. See `docs/files.md`.
#[derive(Clone, Debug)]
struct TreeSearch {
    /// The query in lowercase.
    query: String,
    /// The directories that this search asked the caller to read.
    read: BTreeSet<PathBuf>,
    /// The asked directories whose read has no answer yet.
    waiting: BTreeSet<PathBuf>,
}

/// The loaded state of one directory.
#[derive(Clone, Debug)]
enum DirectoryState {
    /// The read finished.
    Listed {
        identity: DirectoryIdentity,
        entries: Vec<TreeEntry>,
        truncation: Truncation,
    },
    /// The read failed.
    Unreadable,
}

/// The lazy directory tree of one workspace.
///
/// The tree owns the loaded listings, the expansion set, the selection, and the
/// filter. It performs no filesystem work. The caller runs
/// [`read_directory`] for every path that [`FileTree::take_pending_read`]
/// returns and applies the outcome.
///
/// # Examples
///
/// ```
/// use std::path::PathBuf;
///
/// use kvim_workspace::{DirectoryIdentity, DirectoryListing, EntryKind, FileTree, LinkKind, TreeEntry, Truncation};
///
/// let root = PathBuf::from("/workspace");
/// let mut tree = FileTree::new(root.clone());
///
/// // The tree opens with one pending read for the workspace root.
/// assert_eq!(tree.take_pending_read(), Some(root.clone()));
/// tree.apply_listing(DirectoryListing {
///     path: root.clone(),
///     identity: DirectoryIdentity::Root,
///     entries: vec![TreeEntry {
///         name: "main.rs".to_owned(),
///         kind: EntryKind::File,
///         link: LinkKind::Direct,
///     }],
///     truncation: Truncation::Complete,
/// });
///
/// assert_eq!(tree.rows().len(), 1);
/// assert_eq!(tree.selected(), Some(root.join("main.rs").as_path()));
/// ```
#[derive(Debug)]
pub struct FileTree {
    root: PathBuf,
    directories: BTreeMap<PathBuf, DirectoryState>,
    /// Every open directory and the owner that opened it.
    expanded: BTreeMap<PathBuf, Opened>,
    /// The path that holds the listing of each resolved directory.
    identities: BTreeMap<DirectoryIdentity, PathBuf>,
    /// The directories that wait for a read, in the order of the requests.
    pending: VecDeque<PathBuf>,
    /// The members of `pending`: one pending flag for each directory.
    queued: BTreeSet<PathBuf>,
    selected: Option<PathBuf>,
    reveal: Option<PathBuf>,
    hidden: HiddenPolicy,
    search: Option<TreeSearch>,
    rows: Vec<TreeRow>,
}

impl FileTree {
    /// Creates one tree over a workspace root and asks for the first read.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        let mut tree = Self {
            root: root.clone(),
            directories: BTreeMap::new(),
            expanded: BTreeMap::new(),
            identities: BTreeMap::new(),
            pending: VecDeque::new(),
            queued: BTreeSet::new(),
            selected: None,
            reveal: None,
            hidden: HiddenPolicy::Hide,
            search: None,
            rows: Vec::new(),
        };
        tree.expanded.insert(root.clone(), Opened::User);
        tree.push_pending(&root);
        tree
    }

    /// Returns the workspace root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the visible rows in display order.
    #[must_use]
    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    /// Returns the hidden-entry policy.
    #[must_use]
    pub const fn hidden(&self) -> HiddenPolicy {
        self.hidden
    }

    /// Returns the selected path, or `None` while the tree shows no row.
    #[must_use]
    pub fn selected(&self) -> Option<&Path> {
        self.selected.as_deref()
    }

    /// Returns the selected row, or `None` while the tree shows no row.
    #[must_use]
    pub fn selected_row(&self) -> Option<&TreeRow> {
        self.selected_index().map(|index| &self.rows[index])
    }

    /// Returns the directory that receives a create or a paste.
    ///
    /// The directory is the selected directory, the directory of the selected
    /// file, or the workspace root while nothing is selected.
    #[must_use]
    pub fn destination_directory(&self) -> PathBuf {
        match self.selected_row() {
            Some(row) => match row.content {
                RowContent::Directory { .. } => row.path.clone(),
                RowContent::File { .. } | RowContent::Notice(_) => row
                    .path
                    .parent()
                    .map_or_else(|| self.root.clone(), Path::to_path_buf),
            },
            None => self.root.clone(),
        }
    }

    /// Returns the next directory that needs a read, or `None`.
    ///
    /// The caller runs [`read_directory`] on the worker service and
    /// applies the outcome with [`FileTree::apply_listing`] or
    /// [`FileTree::apply_read_failure`].
    pub fn take_pending_read(&mut self) -> Option<PathBuf> {
        while let Some(path) = self.pending.pop_front() {
            self.queued.remove(&path);
            if self.expanded.contains_key(&path) || self.searched(&path) {
                return Some(path);
            }
        }
        None
    }

    /// Applies one completed directory read.
    ///
    /// The reconciliation keeps every expanded directory and the selection while
    /// their entries still exist. It drops the state of an entry that
    /// disappeared.
    pub fn apply_listing(&mut self, listing: DirectoryListing) {
        self.answer_search_read(&listing.path);
        if !self.expanded.contains_key(&listing.path) && !self.searched(&listing.path) {
            // The user collapsed the directory, or the search ended, while the
            // read ran.
            return;
        }
        if self
            .identities
            .get(&listing.identity)
            .is_some_and(|owner| *owner != listing.path)
        {
            // A contained symbolic-link alias can name a directory that the
            // tree already loaded. Keep the alias row, but never repeat that
            // subtree or permit it to form a cycle.
            self.store(listing.path, DirectoryState::Unreadable);
            self.rebuild();
            return;
        }
        let names: BTreeSet<&str> = listing
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Directory)
            .map(|entry| entry.name.as_str())
            .collect();
        let stale = self.stale_descendants(&listing.path, &names);
        for path in stale {
            self.expanded.remove(&path);
            self.forget(&path);
        }

        let path = listing.path.clone();
        self.store(
            listing.path,
            DirectoryState::Listed {
                identity: listing.identity,
                entries: listing.entries,
                truncation: listing.truncation,
            },
        );
        // Only the new listing can hold a new match or a new directory, so
        // the search looks at it alone. A search of a complete workspace
        // therefore costs one listing for each answer.
        self.search_pass(Some(&path));
        self.build_rows();
    }

    /// Stores the state of one directory and keeps the identity index.
    fn store(&mut self, path: PathBuf, state: DirectoryState) {
        self.forget(&path);
        if let DirectoryState::Listed { identity, .. } = &state {
            self.identities.insert(identity.clone(), path.clone());
        }
        self.directories.insert(path, state);
    }

    /// Drops the state of one directory and keeps the identity index.
    fn forget(&mut self, path: &Path) {
        if let Some(DirectoryState::Listed { identity, .. }) = self.directories.remove(path) {
            self.identities.remove(&identity);
        }
    }

    /// Records that one read of the active search has its answer.
    fn answer_search_read(&mut self, path: &Path) {
        if let Some(search) = self.search.as_mut() {
            search.waiting.remove(path);
        }
    }

    /// Records that one directory read failed.
    pub fn apply_read_failure(&mut self, path: &Path) {
        self.answer_search_read(path);
        if !self.expanded.contains_key(path) && !self.searched(path) {
            return;
        }
        self.store(path.to_path_buf(), DirectoryState::Unreadable);
        self.rebuild();
    }

    /// Opens one directory and asks for its listing when it holds none.
    pub fn expand(&mut self, path: &Path) {
        if !self.accepts(path) {
            return;
        }
        // A directory that the user opens survives the end of a search, even
        // when the search opened it first.
        self.expanded.insert(path.to_path_buf(), Opened::User);
        if !self.directories.contains_key(path) {
            self.push_pending(path);
        }
        self.rebuild();
    }

    /// Closes one directory and drops its loaded listing.
    ///
    /// The tree drops the listing, so a closed directory holds no memory and
    /// a later expansion reads current entries. A read that still runs for the
    /// directory finds it closed, and the tree drops its answer.
    pub fn collapse(&mut self, path: &Path) {
        let stale: Vec<PathBuf> = self
            .expanded
            .keys()
            .filter(|loaded| loaded.starts_with(path))
            .cloned()
            .collect();
        for loaded in stale {
            if loaded != self.root {
                self.expanded.remove(&loaded);
            }
            self.forget(&loaded);
        }
        if path == self.root {
            // The root always stays open, so it needs its listing again.
            self.push_pending(&self.root.clone());
        }
        self.rebuild();
    }

    /// Opens one closed directory and closes one open directory.
    pub fn toggle(&mut self, path: &Path) {
        if self.expanded.contains_key(path) {
            self.collapse(path);
        } else {
            self.expand(path);
        }
    }

    /// Asks for a new read of one expanded directory.
    pub fn refresh(&mut self, path: &Path) {
        if !self.expanded.contains_key(path) {
            return;
        }
        self.push_pending(path);
    }

    /// Asks for a new read of every expanded directory, from the root down.
    pub fn refresh_all(&mut self) {
        for path in self.expanded.keys().cloned().collect::<Vec<PathBuf>>() {
            self.push_pending(&path);
        }
    }

    /// Selects one path and expands every directory above it.
    ///
    /// The tree loads only the directories on the path. The selection follows
    /// when the last listing arrives.
    pub fn reveal(&mut self, path: &Path) {
        if !path.starts_with(&self.root) {
            return;
        }
        let mut directory = self.root.clone();
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return;
        };
        let mut components: Vec<_> = relative.components().collect();
        // The last component is the revealed entry itself, not a parent.
        components.pop();
        for component in components {
            directory.push(component);
            self.expand(&directory);
        }
        self.reveal = Some(path.to_path_buf());
        self.rebuild();
    }

    /// Selects one visible path.
    pub fn select(&mut self, path: &Path) {
        if self
            .rows
            .iter()
            .any(|row| row.is_selectable() && row.path == path)
        {
            self.selected = Some(path.to_path_buf());
        }
    }

    /// Moves the selection to the next selectable row.
    pub fn select_next(&mut self) {
        self.select_step(Step::Next);
    }

    /// Moves the selection to the previous selectable row.
    pub fn select_previous(&mut self) {
        self.select_step(Step::Previous);
    }

    /// Moves the selection to the directory that holds the selected entry.
    ///
    /// The parent of a row is the nearest earlier row of a strictly smaller
    /// depth, the one rule that `kvim_ui::parent_row` publishes and that
    /// every kvim row list climbs the same way. A top-level row, and a tree
    /// with no current selection, both leave the selection where it is.
    pub fn select_parent(&mut self) {
        let Some(from) = self.selected_index() else {
            return;
        };
        // The tree holds one section, so every row states section 0
        // directly, instead of an empty collection meaning the same thing.
        let rows = self
            .rows
            .iter()
            .map(|row| ParentScanRow::new(row.depth, 0, row.is_selectable()));
        let Some(parent) = parent_row(rows, from) else {
            return;
        };
        self.selected = Some(self.rows[parent].path.clone());
    }

    /// Shows dotfiles and the named files, or hides them again.
    pub fn toggle_hidden(&mut self) {
        self.hidden = self.hidden.toggled();
        self.rebuild();
    }

    /// Starts one search, or refines the query of the active one.
    ///
    /// The search keeps every row. It marks the names that hold the query and
    /// opens the directories that hold a match, so the reader keeps the tree
    /// that the search found the match in. An empty query ends the search.
    ///
    /// The tree compares without case. The search reads the directories that
    /// the tree never listed, one listing after the other, until a new query
    /// or [`FileTree::end_search`] stops it (D-023).
    /// [`FileTree::search_reads_waiting`] reports the progress.
    pub fn start_search(&mut self, query: &str) {
        let query: String = query.chars().flat_map(char::to_lowercase).collect();
        if query.is_empty() {
            self.end_search();
            return;
        }
        match self.search.as_mut() {
            // A refined query reuses the listings that this search already
            // read, so a longer query never asks for one directory twice.
            Some(search) => search.query = query,
            None => {
                self.search = Some(TreeSearch {
                    query,
                    read: BTreeSet::new(),
                    waiting: BTreeSet::new(),
                });
            }
        }
        self.rebuild();
    }

    /// Ends the active search and restores the expansion of the user.
    ///
    /// The expansion map carries the owner of every open directory, so the
    /// restore is one commit over that map instead of a rollback: every
    /// directory that the search opened closes, and every directory that the
    /// user opened stays open. A directory that disappeared meanwhile holds no
    /// listing and no row, so it leaves the same consistent state behind.
    pub fn end_search(&mut self) {
        if self.search.take().is_none() {
            return;
        }
        self.expanded.retain(|_, opened| *opened == Opened::User);
        // A listing outside the expansion set would hold memory while it
        // shows no row, so the tree drops it exactly as a collapse does.
        let expanded = &self.expanded;
        self.directories
            .retain(|path, _| expanded.contains_key(path));
        self.identities
            .retain(|_, path| expanded.contains_key(path));
        self.rebuild();
    }

    /// Returns the number of directory reads that the active search waits for.
    ///
    /// The value is 0 without a search and after the search read every
    /// directory, so a caller shows a progress mark while it is larger.
    #[must_use]
    pub fn search_reads_waiting(&self) -> usize {
        self.search
            .as_ref()
            .map_or(0, |search| search.waiting.len())
    }

    /// Returns the number of open directories that wait for their first
    /// listing, and the number of search reads that wait.
    ///
    /// The value is 0 when every open directory shows a listing and no search
    /// reads, so a caller shows a progress mark while it is larger. A refresh
    /// of a listed directory keeps its old listing and counts for nothing.
    #[must_use]
    pub fn reads_waiting(&self) -> usize {
        let opened = self
            .expanded
            .keys()
            .filter(|path| !self.directories.contains_key(*path))
            .count();
        opened + self.search_reads_waiting()
    }

    /// Returns the query of the active search, or `None`.
    #[must_use]
    pub fn search_query(&self) -> Option<&str> {
        self.search.as_ref().map(|search| search.query.as_str())
    }

    /// Returns the index of the selected row.
    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.rows
            .iter()
            .position(|row| row.is_selectable() && row.path == selected)
    }

    /// Moves the selection by one selectable row.
    fn select_step(&mut self, step: Step) {
        let Some(current) = self.selected_index() else {
            self.selected = self.first_selectable();
            return;
        };
        let next = match step {
            Step::Next => self
                .rows
                .iter()
                .skip(current + 1)
                .find(|row| row.is_selectable()),
            Step::Previous => self.rows[..current]
                .iter()
                .rev()
                .find(|row| row.is_selectable()),
        };
        if let Some(row) = next {
            self.selected = Some(row.path.clone());
        }
    }

    /// Returns the path of the first selectable row.
    fn first_selectable(&self) -> Option<PathBuf> {
        self.rows
            .iter()
            .find(|row| row.is_selectable())
            .map(|row| row.path.clone())
    }

    /// Reports whether the active search asked for one directory listing.
    fn searched(&self, path: &Path) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.read.contains(path))
    }

    /// Opens the loaded directories that hold a match of the active search.
    ///
    /// A match may sit below a closed directory, so the search opens that
    /// directory and every directory above it. `changed` names the one listing
    /// that is new, or `None` when the query or the policy changed and every
    /// loaded listing counts.
    fn open_matched_directories(&mut self, changed: Option<&Path>) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        let holds = |state: &DirectoryState| {
            let DirectoryState::Listed { entries, .. } = state else {
                return false;
            };
            entries.iter().any(|entry| {
                keeps(self.hidden, &entry.name) && name_match(&entry.name, &search.query).is_some()
            })
        };
        let holders: Vec<PathBuf> = match changed {
            Some(path) => self
                .directories
                .get(path)
                .filter(|state| holds(state))
                .map(|_| path.to_path_buf())
                .into_iter()
                .collect(),
            None => self
                .directories
                .iter()
                .filter(|(_, state)| holds(state))
                .map(|(path, _)| path.clone())
                .collect(),
        };
        for holder in holders {
            self.open_for_search(&holder);
        }
    }

    /// Opens one directory and every directory above it for the search.
    ///
    /// The call never replaces the owner of a directory that the user opened,
    /// so the end of the search keeps that directory open.
    fn open_for_search(&mut self, directory: &Path) {
        let Ok(relative) = directory.strip_prefix(&self.root) else {
            return;
        };
        let mut path = self.root.clone();
        for component in relative.components() {
            path.push(component);
            if !self.accepts(&path) {
                return;
            }
            self.expanded.entry(path.clone()).or_insert(Opened::Search);
        }
    }

    /// Asks for the listings that the active search still needs.
    ///
    /// A match may sit inside a directory that the tree never listed, so the
    /// search reads the directories of every loaded listing. Each answer adds
    /// the directories of its own listing, so the search reaches the complete
    /// workspace and asks for no directory twice. `changed` has the meaning of
    /// [`Self::open_matched_directories`].
    fn queue_search_reads(&mut self, changed: Option<&Path>) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        let mut wanted: Vec<PathBuf> = Vec::new();
        let mut collect = |directory: &Path, state: &DirectoryState| {
            let DirectoryState::Listed { entries, .. } = state else {
                return;
            };
            for entry in entries {
                if entry.kind != EntryKind::Directory || !keeps(self.hidden, &entry.name) {
                    continue;
                }
                let path = directory.join(&entry.name);
                if self.directories.contains_key(&path)
                    || search.read.contains(&path)
                    || self.queued.contains(&path)
                    || !self.accepts(&path)
                {
                    continue;
                }
                wanted.push(path);
            }
        };
        match changed {
            Some(path) => {
                if let Some(state) = self.directories.get(path) {
                    collect(path, state);
                }
            }
            None => {
                for (directory, state) in &self.directories {
                    collect(directory, state);
                }
            }
        }
        let Some(search) = self.search.as_mut() else {
            debug_assert!(false, "the guard above returned without an active search");
            return;
        };
        for path in wanted {
            search.read.insert(path.clone());
            search.waiting.insert(path.clone());
            if self.queued.insert(path.clone()) {
                self.pending.push_back(path);
            }
        }
    }

    /// Marks the rows whose name holds the query of the active search.
    fn mark_matches(&self, rows: &mut [TreeRow]) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        for row in rows {
            row.matched = row.name().and_then(|name| name_match(name, &search.query));
        }
    }

    /// Reports whether one path may hold loaded state.
    ///
    /// The tree has no depth of its own. The read of a path that the host
    /// cannot name fails, and its row shows that.
    fn accepts(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// Asks for the read of one directory.
    ///
    /// A directory waits once, so the queue holds at most one request for each
    /// directory that the user or the search opened, and no read is dropped.
    fn push_pending(&mut self, path: &Path) {
        if self.queued.insert(path.to_path_buf()) {
            self.pending.push_back(path.to_path_buf());
        }
    }

    /// Returns the loaded state of every entry that one new listing removed.
    fn stale_descendants(&self, directory: &Path, names: &BTreeSet<&str>) -> Vec<PathBuf> {
        // The paths below one directory follow it directly in path order, so
        // the scan reads those alone.
        let below = (Bound::Excluded(directory), Bound::Unbounded);
        self.expanded
            .range::<Path, _>(below)
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(directory))
            .chain(
                self.directories
                    .range::<Path, _>(below)
                    .map(|(path, _)| path)
                    .take_while(|path| path.starts_with(directory)),
            )
            .filter(|path| {
                let Ok(relative) = path.strip_prefix(directory) else {
                    return false;
                };
                relative
                    .components()
                    .next()
                    .and_then(|first| first.as_os_str().to_str())
                    .is_none_or(|first| !names.contains(first))
            })
            .cloned()
            .collect()
    }

    /// Rebuilds the visible rows and reconciles the selection.
    fn rebuild(&mut self) {
        self.search_pass(None);
        self.build_rows();
    }

    /// Lets the active search open directories and ask for listings.
    ///
    /// A search may open one directory, so it runs before the rows exist.
    fn search_pass(&mut self, changed: Option<&Path>) {
        self.open_matched_directories(changed);
        self.queue_search_reads(changed);
    }

    /// Builds the visible rows from the loaded state.
    fn build_rows(&mut self) {
        let mut rows = Vec::new();
        self.collect_rows(&self.root.clone(), 0, &mut rows);
        self.mark_matches(&mut rows);
        self.rows = rows;

        if let Some(target) = self.reveal.clone()
            && self.rows.iter().any(|row| row.path == target)
        {
            self.selected = Some(target);
            self.reveal = None;
        }
        if self.selected_index().is_some() {
            return;
        }
        // The selected entry disappeared. Keep the closest visible ancestor, so
        // a refresh after a deletion never jumps to an unrelated row.
        let ancestor = self.selected.as_deref().and_then(|selected| {
            selected
                .ancestors()
                .skip(1)
                .find(|path| {
                    self.rows
                        .iter()
                        .any(|row| row.is_selectable() && row.path == *path)
                })
                .map(Path::to_path_buf)
        });
        self.selected = ancestor.or_else(|| self.first_selectable());
    }

    /// Appends the rows of one expanded directory.
    ///
    /// Every entry that the hidden policy keeps becomes one row. A search marks
    /// the matching rows instead of removing the others, so the visible tree
    /// stays the tree that the reader navigated.
    ///
    /// Two notice rows may follow the entries of one directory: the report of an
    /// incomplete or failed read, and the count of the entries that the hidden
    /// policy keeps out. The count comes last, because it reports a choice of
    /// the reader instead of a limit of the read.
    fn collect_rows(&self, directory: &Path, depth: usize, rows: &mut Vec<TreeRow>) {
        let state = self.directories.get(directory);
        let entries = match state {
            Some(DirectoryState::Listed { entries, .. }) => entries.as_slice(),
            Some(DirectoryState::Unreadable) | None => &[],
        };

        let mut hidden = 0_usize;
        for entry in entries {
            if !keeps(self.hidden, &entry.name) {
                hidden = hidden.saturating_add(1);
                continue;
            }
            let path = directory.join(&entry.name);
            let content = match entry.kind {
                EntryKind::File => RowContent::File {
                    name: entry.name.clone(),
                    link: entry.link,
                },
                EntryKind::Directory => RowContent::Directory {
                    name: entry.name.clone(),
                    link: entry.link,
                    expansion: self.expansion_of(&path),
                },
            };
            let open = matches!(
                content,
                RowContent::Directory {
                    expansion: Expansion::Expanded,
                    ..
                }
            );
            rows.push(TreeRow {
                path: path.clone(),
                depth,
                content,
                matched: None,
            });
            if open {
                self.collect_rows(&path, depth + 1, rows);
            }
        }

        // The notice reports an incomplete or failed read instead of showing a
        // partial directory without a reason.
        let notice = match state {
            Some(DirectoryState::Unreadable) => Some(Notice::Unreadable),
            Some(DirectoryState::Listed {
                truncation: Truncation::Truncated { shown, total },
                ..
            }) => Some(Notice::Truncated {
                shown: *shown,
                total: *total,
            }),
            _ => None,
        };
        if let Some(notice) = notice {
            rows.push(TreeRow {
                path: directory.to_path_buf(),
                depth,
                content: RowContent::Notice(notice),
                matched: None,
            });
        }
        if hidden > 0 {
            debug_assert!(
                self.hidden == HiddenPolicy::Hide,
                "the policy that shows every entry hides none of them"
            );
            rows.push(TreeRow {
                path: directory.to_path_buf(),
                depth,
                content: RowContent::Notice(Notice::Hidden { count: hidden }),
                matched: None,
            });
        }
    }

    /// Returns the expansion state of one directory path.
    fn expansion_of(&self, path: &Path) -> Expansion {
        if !self.expanded.contains_key(path) {
            return Expansion::Collapsed;
        }
        if self.directories.contains_key(path) {
            Expansion::Expanded
        } else {
            Expansion::Pending
        }
    }
}

/// Returns the characters of one name that hold the query.
///
/// The comparison runs over characters, never over bytes, and it ignores the
/// case, exactly as the buffer search does. The result therefore indexes the
/// characters of the original name.
fn name_match(name: &str, query: &str) -> Option<NameMatch> {
    debug_assert!(
        !query.is_empty(),
        "an empty query ends the search instead of matching every name"
    );
    let needle: Vec<char> = query.chars().collect();
    let haystack: Vec<char> = name.chars().collect();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|start| {
            haystack[*start..]
                .iter()
                .zip(&needle)
                .all(|(left, right)| left == right || left.to_lowercase().eq(right.to_lowercase()))
        })
        .map(|start| NameMatch {
            start,
            len: needle.len(),
        })
}

/// The direction of one selection move.
enum Step {
    Next,
    Previous,
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
