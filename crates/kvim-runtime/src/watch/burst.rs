//! The typed events and the coalesced bursts of the workspace watcher.
//!
//! The values here are pure: they read no file and hold no clock. The
//! watcher in the parent module fills them, and a consumer reads them. See
//! `docs/files.md` and `docs/changes.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;

use kvim_path::{
    WorktreeConfinementError, WorktreeDirectoryPath, WorktreeRelativePath,
    WorktreeRelativePathError, WorktreeRoot,
};

/// What happened to one watched path.
///
/// The value names the effect on the directory that holds the path, never the
/// platform mechanism that produced it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchKind {
    /// One entry appeared in its directory.
    Created,
    /// One entry disappeared from its directory.
    Removed,
    /// One entry took another name, or another directory.
    Renamed,
    /// The content or the metadata of one entry changed.
    ///
    /// The directory of the entry keeps exactly the same entries.
    Modified,
    /// The platform reported a change without naming its kind.
    ///
    /// The directory of the path may hold other entries now, so a consumer must
    /// treat the value like a structural change.
    Unknown,
}

impl WatchKind {
    /// Reports whether the directory of the path may hold other entries now.
    #[must_use]
    pub const fn changes_listing(self) -> bool {
        match self {
            Self::Created | Self::Removed | Self::Renamed | Self::Unknown => true,
            Self::Modified => false,
        }
    }
}

/// One filesystem change of the watched tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatchEvent {
    pub(super) root: Arc<WorktreeRoot>,
    /// The absolute path that changed.
    pub path: PathBuf,
    /// The effect of the change.
    pub kind: WatchKind,
}

impl WatchEvent {
    /// Validates one platform path against its watcher root.
    ///
    /// Existing symbolic links must resolve inside the root. Missing paths are
    /// accepted for removal events after their nearest existing parent passes
    /// confinement.
    pub fn new(
        root: Arc<WorktreeRoot>,
        path: PathBuf,
        kind: WatchKind,
    ) -> Result<Self, WatchEventError> {
        let relative = path
            .strip_prefix(root.as_path())
            .map_err(|_| WatchEventError::OutsideRoot)?;
        let relative = WorktreeRelativePath::new(relative)?;
        root.resolve_directory(&WorktreeDirectoryPath::Relative(relative.clone()))?;
        Ok(Self {
            path: root.as_path().join(relative.as_path()),
            root,
            kind,
        })
    }
}

/// A platform event path rejected by its watcher root.
#[derive(Debug, Error)]
pub enum WatchEventError {
    /// The platform path belongs to another filesystem root.
    #[error("the watch event lies outside its worktree root")]
    OutsideRoot,
    /// The relative event path is structurally invalid.
    #[error("the watch event path is invalid")]
    InvalidPath(#[from] WorktreeRelativePathError),
    /// The event target does not remain confined to the worktree.
    #[error("the watch event target is not confined to the worktree")]
    Confinement(#[from] WorktreeConfinementError),
}

/// Whether one burst holds every event of its window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WatchFidelity {
    /// The burst holds every event that the window produced.
    #[default]
    Complete,
    /// The platform lost at least one event of the window, an event named a
    /// path that its root refuses, or no watch observed the window at all.
    ///
    /// The named directories and files are incomplete, so a consumer that
    /// needs the complete state must read every directory and file that it
    /// holds.
    Dropped,
}

/// The part of the workspace that carries no watch.
///
/// The default value names no gap, so a registration that covers the whole
/// workspace reports nothing. Every burst carries the coverage of the
/// registration that ran before it.
///
/// The two causes need two different actions. The host refuses a watch at a
/// limit of the host, which the user raises. A directory whose path the
/// worktree path type refuses, or whose name `notify` cannot receive, carries
/// no watch at all, so the user reads it by hand.
///
/// # Examples
///
/// ```
/// use kvim_runtime::WatchCoverage;
///
/// assert!(WatchCoverage::default().is_complete());
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WatchCoverage {
    /// The number of directories that the platform refused to watch.
    ///
    /// A directory that another program removed between the walk and the watch
    /// call counts nothing. That directory holds no entry to watch, and its
    /// parent still reports the removal.
    pub refused: usize,
    /// Whether the watch limit of the host caused at least one refusal.
    ///
    /// [`watch_limit_setting`] names the setting that holds that limit.
    pub at_limit: bool,
    /// Whether the walk left out a directory that no watch can name.
    ///
    /// The worktree path type refuses a path above its byte bound or its
    /// component bound, `notify` receives no name that is not UTF-8, and the
    /// registration skips a directory that does not stay inside the worktree.
    /// The walk itself has no bound of its own (D-022).
    pub truncated: bool,
}

impl WatchCoverage {
    /// Reports whether every directory of the workspace carries one watch.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        self.refused == 0 && !self.truncated
    }

    /// Adds every gap of `other` to the gaps of this value.
    pub(super) const fn merge(&mut self, other: Self) {
        self.refused = self.refused.saturating_add(other.refused);
        self.at_limit |= other.at_limit;
        self.truncated |= other.truncated;
    }
}

/// The coalesced filesystem changes of one window.
///
/// The value is the whole result of one burst: the directories whose listing may
/// have changed, the files that changed, and whether the platform lost an
/// event.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use kvim_path::WorktreeRoot;
/// use kvim_runtime::{WatchBatch, WatchEvent, WatchFidelity, WatchKind};
///
/// let root = Arc::new(WorktreeRoot::open(std::env::current_dir()?)?);
/// let mut batch = WatchBatch::default();
/// batch.push(&WatchEvent::new(
///     Arc::clone(&root),
///     root.as_path().join("src/main.rs"),
///     WatchKind::Created,
/// )?);
/// // A second change of the same directory adds no second read.
/// batch.push(&WatchEvent::new(
///     Arc::clone(&root),
///     root.as_path().join("src/lib.rs"),
///     WatchKind::Created,
/// )?);
///
/// assert_eq!(batch.directories(), [root.as_path().join("src")]);
/// // Each file keeps its own name, and the last named file comes last.
/// assert_eq!(
///     batch.files(),
///     [root.as_path().join("src/main.rs"), root.as_path().join("src/lib.rs")]
/// );
/// assert_eq!(batch.fidelity(), WatchFidelity::Complete);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchBatch {
    root: Option<Arc<WorktreeRoot>>,
    pub(super) directories: BTreeSet<PathBuf>,
    pub(super) files: NamedPaths<PathBuf>,
    fidelity: WatchFidelity,
    coverage: WatchCoverage,
}

impl WatchBatch {
    pub(super) fn new(root: Arc<WorktreeRoot>) -> Self {
        Self {
            root: Some(root),
            ..Self::default()
        }
    }

    /// Adds one event to the burst.
    ///
    /// A change that keeps the entries of its directory records the content
    /// change alone, so a write inside one file never asks for a directory read.
    /// A burst names watched directories only, so the number of watched
    /// directories bounds it (D-022).
    ///
    /// Every kind names the path of the event as one changed file, so a
    /// content change, a created file, and both names of a rename each reach
    /// the consumer. Each entry names one entry of a watched directory, so the
    /// structure bounds the set (D-022).
    pub fn push(&mut self, event: &WatchEvent) {
        match self.root.as_ref() {
            Some(root) if root != &event.root => {
                self.fidelity = WatchFidelity::Dropped;
                return;
            }
            Some(_) => {}
            None => self.root = Some(Arc::clone(&event.root)),
        }
        self.files.name(event.path.clone());
        if !event.kind.changes_listing() {
            return;
        }
        let Some(directory) = event.path.parent() else {
            // A path without a parent is the filesystem root, which no
            // workspace watch reports.
            debug_assert!(false, "every watched path lies below the watched root");
            return;
        };
        if self.directories.contains(directory) {
            return;
        }
        self.directories.insert(directory.to_path_buf());
    }

    /// Adds every directory and every gap of a later burst to this one.
    ///
    /// The published slot holds one burst. A burst that arrives while the
    /// consumer still reads merges into the waiting one, so the consumer loses
    /// no directory and no report of a lost event.
    pub(super) fn merge(&mut self, later: Self) {
        debug_assert!(
            self.root.is_none() || later.root.is_none() || self.root == later.root,
            "one watcher publishes the bursts of one root"
        );
        if self.root.is_none() {
            self.root = later.root;
        }
        self.directories.extend(later.directories);
        self.files.extend(later.files);
        if later.fidelity == WatchFidelity::Dropped {
            self.fidelity = WatchFidelity::Dropped;
        }
        self.coverage.merge(later.coverage);
    }

    /// Records that this burst misses at least one event.
    pub const fn drop_events(&mut self) {
        self.fidelity = WatchFidelity::Dropped;
    }

    /// Records the part of the workspace that carries no watch.
    ///
    /// The registration that ran before this burst produces the value, so the
    /// burst that opens the stream carries the coverage of the first walk.
    pub const fn set_coverage(&mut self, coverage: WatchCoverage) {
        self.coverage = coverage;
    }

    /// Returns the part of the workspace that carries no watch.
    #[must_use]
    pub const fn coverage(&self) -> WatchCoverage {
        self.coverage
    }

    /// Returns the directories whose listing may have changed, in path order.
    #[must_use]
    pub fn directories(&self) -> Vec<PathBuf> {
        self.directories.iter().cloned().collect()
    }

    /// Returns the changed files, the file that the watcher named last at the
    /// end.
    ///
    /// A path can name a directory that carries no watch, such as one that the
    /// host refused. The read of the consumer finds that out.
    #[must_use]
    pub fn files(&self) -> Vec<PathBuf> {
        self.files.in_order()
    }

    /// Returns the root that validated this burst, or `None` before any event.
    #[must_use]
    pub fn root(&self) -> Option<&WorktreeRoot> {
        self.root.as_deref()
    }

    /// Returns whether the burst holds every event of its window.
    #[must_use]
    pub const fn fidelity(&self) -> WatchFidelity {
        self.fidelity
    }
}

/// Reports whether one ignored name lies on the path below the watched root.
///
/// The comparison starts below the root, so a workspace whose own directory
/// carries an ignored name still reports every change inside it.
#[must_use]
pub fn is_ignored(root: &Path, path: &Path, ignored: &[&str]) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        // A path outside the watched root belongs to no workspace directory.
        return true;
    };
    relative.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| ignored.contains(&name))
    })
}

/// A set of paths in the order of their last naming.
///
/// A path that is named again moves to the end, so the newest change comes
/// last. Each path appears once, so the paths that the owner names bound the
/// set (D-022).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct NamedPaths<P: Ord> {
    /// The rank of the last naming of each path.
    ranks: BTreeMap<P, u64>,
    /// The rank of the next naming.
    next: u64,
}

impl<P: Ord> Default for NamedPaths<P> {
    fn default() -> Self {
        Self {
            ranks: BTreeMap::new(),
            next: 0,
        }
    }
}

impl<P: Ord + Clone> NamedPaths<P> {
    /// Names one path, after every path named before it.
    pub(super) fn name(&mut self, path: P) {
        self.ranks.insert(path, self.next);
        // One naming for each event of one process cannot reach the end of
        // the rank range.
        self.next = self.next.saturating_add(1);
    }

    /// Names every path of a later set, in its own order.
    pub(super) fn extend(&mut self, later: Self) {
        for path in later.in_order() {
            self.name(path);
        }
    }

    /// Keeps the paths for which `keep` returns true.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&P) -> bool) {
        self.ranks.retain(|path, _| keep(path));
    }

    /// Returns the paths, the last named one at the end.
    pub(super) fn in_order(&self) -> Vec<P> {
        let mut ranked: Vec<(u64, &P)> = self
            .ranks
            .iter()
            .map(|(path, rank)| (*rank, path))
            .collect();
        ranked.sort_unstable_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, path)| path.clone()).collect()
    }
}
