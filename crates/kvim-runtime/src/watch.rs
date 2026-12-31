//! The portable filesystem watcher of one workspace root.
//!
//! The service is the only place that speaks to `notify`. It converts every
//! platform event into one typed [`WatchEvent`], drops the paths that the caller
//! ignores, and coalesces the events of one burst into one [`WatchBatch`]. No
//! `notify` type leaves this module, so no consumer branches on a platform
//! detail. See `docs/files.md` and `docs/responsiveness.md`.
//!
//! One logical change writes many platform events: a compiler run writes
//! thousands of them, and one editor save writes several. The service therefore
//! collects events for [`WATCH_COALESCE_WINDOW`] before it publishes, so the
//! terminal event loop reads one value for one burst.
//!
//! No queue stands between the platform and the consumer. The platform
//! callback marks the watched directory of each event in one set, so the set
//! holds at most one mark for each watched directory. The coalescing task
//! publishes into one slot, and a new burst merges into a burst that still
//! waits there. Nothing is dropped at either place. The platform itself can
//! still lose events, and the service reports that loss as
//! [`WatchFidelity::Dropped`], so the consumer knows that its knowledge of the
//! change is incomplete and can read the complete state again.
//!
//! The registration runs inside the coalescing task, not inside
//! [`FileWatcher::start`], so the consumer draws its first frame before the
//! first watch exists. No watch covers that window, so the first published
//! burst reports [`WatchFidelity::Dropped`] as a lost event does.
//!
//! The service watches the complete workspace. Its only bound is the watch
//! limit of the host (D-022). The platform refuses a watch at that limit, and a
//! directory whose path the worktree path type refuses carries no watch. Every
//! burst therefore carries one [`WatchCoverage`], which names the gap and its
//! cause, so the consumer keeps every feature and still knows what the watch
//! does not cover.

use std::collections::{BTreeSet, VecDeque};
use std::ffi;
use std::fmt;
#[cfg(test)]
use std::fs;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::task;

use notify::event::{EventKind, ModifyKind};
use notify::{Config, ErrorKind, PathOp, RecommendedWatcher, Watcher};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use kvim_path::{
    ResolvedTargetState, WorktreeConfinementError, WorktreeDirectoryPath, WorktreeRelativePath,
    WorktreeRelativePathError, WorktreeRoot,
};

/// The time that one burst collects events before the service publishes it.
///
/// One logical change writes many platform events, and a build writes
/// thousands. The window turns one burst into one published value.
///
/// Anchor (D-022): the value is the default `debounce_delay` of the file
/// system watchers of nvim-tree, which is the file tree of the reference
/// configuration (D-007). The value is a delay and not a limit: a longer burst
/// publishes one value for each window, and no event is lost at its end.
pub const WATCH_COALESCE_WINDOW: Duration = Duration::from_millis(50);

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
    root: Arc<WorktreeRoot>,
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
    /// The named directories are incomplete, so a consumer that needs the
    /// complete state must read every directory that it holds.
    Dropped,
}

/// Returns the name of the host setting that bounds the number of watches.
///
/// A host that refuses a watch needs an action of the user, so the report of
/// that refusal names the setting that holds the limit. This module is the one
/// portable boundary of the watcher, so the name never reaches a consumer as a
/// platform branch. A platform that publishes no such name returns `None`, and
/// the report then names the limit alone.
///
/// See `docs/files.md`.
#[must_use]
pub const fn watch_limit_setting() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        Some("fs.inotify.max_user_watches")
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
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
    const fn merge(&mut self, other: Self) {
        self.refused = self.refused.saturating_add(other.refused);
        self.at_limit |= other.at_limit;
        self.truncated |= other.truncated;
    }
}

/// The coalesced filesystem changes of one window.
///
/// The value is the whole result of one burst: the directories whose listing may
/// have changed, and whether the platform lost an event.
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
/// assert_eq!(batch.fidelity(), WatchFidelity::Complete);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchBatch {
    root: Option<Arc<WorktreeRoot>>,
    directories: BTreeSet<PathBuf>,
    fidelity: WatchFidelity,
    coverage: WatchCoverage,
}

impl WatchBatch {
    fn new(root: Arc<WorktreeRoot>) -> Self {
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
    pub fn push(&mut self, event: &WatchEvent) {
        match self.root.as_ref() {
            Some(root) if root != &event.root => {
                self.fidelity = WatchFidelity::Dropped;
                return;
            }
            Some(_) => {}
            None => self.root = Some(Arc::clone(&event.root)),
        }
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
    fn merge(&mut self, later: Self) {
        debug_assert!(
            self.root.is_none() || later.root.is_none() || self.root == later.root,
            "one watcher publishes the bursts of one root"
        );
        if self.root.is_none() {
            self.root = later.root;
        }
        self.directories.extend(later.directories);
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

/// The reason that no watcher runs over the workspace.
///
/// A rejected watcher is a normal state. The caller keeps every other feature
/// and refreshes the tree by hand instead.
#[derive(Debug, Error)]
pub enum WatchError {
    /// The platform refused the watch.
    #[error("the filesystem watcher could not start")]
    Start(#[source] notify::Error),
}

/// Returns the typed kind of one platform event.
///
/// A read never changes an entry, so it produces no value at all.
const fn classify(kind: EventKind) -> Option<WatchKind> {
    match kind {
        EventKind::Create(_) => Some(WatchKind::Created),
        EventKind::Remove(_) => Some(WatchKind::Removed),
        EventKind::Modify(ModifyKind::Name(_)) => Some(WatchKind::Renamed),
        EventKind::Modify(_) => Some(WatchKind::Modified),
        EventKind::Access(_) => None,
        EventKind::Any | EventKind::Other => Some(WatchKind::Unknown),
    }
}

/// The marks of the platform callback, and the wake signal of the coalescer.
///
/// The callback and the coalescing task share the value. The callback holds
/// the lock for one set insertion and makes no system call under it, so it
/// always returns at once. No queue exists, so no event waits and no event is
/// dropped here.
#[derive(Default)]
struct WatchMarks {
    state: Mutex<MarkState>,
    /// Wakes the coalescing task. One stored permit is enough, because the
    /// task reads every mark of the set at once.
    wake: Notify,
}

/// The state under the lock of [`WatchMarks`].
#[derive(Default)]
struct MarkState {
    /// Every directory that the registration covers, or adds at this moment.
    ///
    /// The callback reads the set to keep a removed file apart from a removed
    /// watched directory, so [`RegistrationChange::replaced`] never holds more
    /// entries than the registration holds directories.
    watched: BTreeSet<WorktreeDirectoryPath>,
    /// The marks since the coalescing task last took them.
    change: RegistrationChange,
}

impl WatchMarks {
    /// Locks the state. A panic under the lock leaves plain sets behind, which
    /// stay valid, so the poison flag carries no information.
    fn lock(&self) -> MutexGuard<'_, MarkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records that the platform lost at least one event, and wakes the task.
    fn mark_lost(&self) {
        let mut state = self.lock();
        state.change.touched = true;
        state.change.lost = true;
        drop(state);
        self.wake.notify_one();
    }

    /// Takes every mark and leaves the empty set behind.
    fn take(&self) -> RegistrationChange {
        mem::take(&mut self.lock().change)
    }

    /// Replaces the set of watched directories that the callback reads.
    fn set_watched(&self, watched: BTreeSet<WorktreeDirectoryPath>) {
        self.lock().watched = watched;
    }

    /// Adds the directories of one batch before the platform receives them.
    ///
    /// A directory can disappear directly after its watch call. The callback
    /// must know the directory at that moment already, or it would read the
    /// removal as the removal of a file.
    fn extend_watched(&self, directories: &[WorktreeDirectoryPath]) {
        self.lock().watched.extend(directories.iter().cloned());
    }
}

impl MarkState {
    /// Marks the directory of one changed path.
    ///
    /// A path whose directory lies outside the root, or whose directory the
    /// worktree path type refuses, marks the burst as lost. The watched root
    /// itself is such a path: the platform names it when the root disappears.
    fn mark(&mut self, root: &WorktreeRoot, path: &Path, kind: WatchKind) {
        self.change.touched = true;
        if !kind.changes_listing() {
            return;
        }
        let Some(parent) = path
            .parent()
            .and_then(|parent| directory_path(root, parent))
        else {
            self.change.lost = true;
            return;
        };
        self.change.changed.insert(parent);
        if kind == WatchKind::Created {
            return;
        }
        if let Some(directory) = directory_path(root, path)
            && self.watched.contains(&directory)
        {
            self.change.replaced.insert(directory);
        }
    }
}

/// Marks the directories of one platform event, inside the platform callback.
///
/// The call performs no filesystem work and no allocation above one path for
/// each mark. It drops a path below an ignored name before any mark.
fn mark_notify_result(
    result: notify::Result<notify::Event>,
    marks: &WatchMarks,
    root: &WorktreeRoot,
    ignored: &[&str],
) {
    let event = match result {
        Ok(event) => event,
        Err(_) => {
            marks.mark_lost();
            return;
        }
    };
    if event.need_rescan() {
        // The platform lost events and names no path. Linux reports a full
        // kernel queue this way, with a kind that carries no change.
        marks.mark_lost();
        return;
    }
    let Some(kind) = classify(event.kind) else {
        return;
    };
    let mut marked = false;
    let mut state = marks.lock();
    for path in &event.paths {
        if path.starts_with(root.as_path()) && is_ignored(root.as_path(), path, ignored) {
            continue;
        }
        state.mark(root, path, kind);
        marked = true;
    }
    drop(state);
    if marked {
        marks.wake.notify_one();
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

/// The directories of one walk, and whether the walk left one out.
struct WalkOutcome {
    /// Every kept directory that the walk reached, in the order that it read
    /// them.
    directories: Vec<WorktreeDirectoryPath>,
    /// Whether the worktree path type refused the path of one directory.
    ///
    /// The path bound is the only bound of the walk, and it is the bound of
    /// the host (`PATH_MAX`). Such a directory carries no watch, and the burst
    /// reports the gap.
    truncated: bool,
}

/// Returns `start` and every kept directory below it that `registered` misses.
///
/// The walk always reads `start`, so a directory that already carries a watch
/// still reports the directories that appeared inside it. It reports `start`
/// itself only when `registered` does not hold it. It skips a directory whose
/// name `ignored` holds, and it reads no directory below such a name.
///
/// The walk stops at a directory that `registered` already holds, because that
/// directory reports its own new entries through its own watch. One walk
/// therefore costs one directory read for each directory that a burst names.
///
/// The walk skips a directory that it cannot read, because an unreadable
/// subtree reports no change to any reader. It also skips a symbolic link,
/// because the type comes from the directory read and names the link itself, so
/// no link builds a cycle and no tree is watched twice.
///
/// The walk has no count bound, no depth bound, and no bound for one directory
/// read (D-022). It ends for three reasons of its structure. It enters no
/// link, so it reads each directory of the tree once. Every path is a
/// [`WorktreeRelativePath`], so the path bound of that type ends a chain of
/// directories, and [`WalkOutcome::truncated`] reports the refused one. The
/// owner of the watch stops the walk through `cancellation` (D-023), and a
/// stopped walk returns the directories that it reached.
fn unregistered_directories(
    root: &WorktreeRoot,
    start: &WorktreeDirectoryPath,
    ignored: &[&str],
    registered: &BTreeSet<WorktreeDirectoryPath>,
    cancellation: &CancellationToken,
) -> WalkOutcome {
    let mut outcome = WalkOutcome {
        directories: Vec::new(),
        truncated: false,
    };
    if !registered.contains(start)
        && !is_ignored(root.as_path(), &start.display_path(root), ignored)
    {
        outcome.directories.push(start.clone());
    }
    let mut queue: VecDeque<WorktreeDirectoryPath> = VecDeque::new();
    queue.push_back(start.clone());
    while let Some(directory) = queue.pop_front() {
        if cancellation.is_cancelled() {
            return outcome;
        }
        let Ok(listing) = root.directory().read_dir(directory.capability_path()) else {
            // An unreadable directory reports no change of its own entries, and
            // its parent still reports every change of the directory itself.
            continue;
        };
        for entry in listing {
            let Ok(entry) = entry else {
                continue;
            };
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(path) = watch_child_path(&directory, &entry.file_name()) else {
                outcome.truncated = true;
                continue;
            };
            let path = WorktreeDirectoryPath::Relative(path);
            // The registration and the callback ask the same question, so the
            // two filters can never disagree about one entry.
            if is_ignored(root.as_path(), &path.display_path(root), ignored) {
                continue;
            }
            if registered.contains(&path) {
                continue;
            }
            outcome.directories.push(path.clone());
            queue.push_back(path);
        }
    }
    outcome
}

fn watch_child_path(
    directory: &WorktreeDirectoryPath,
    name: &ffi::OsStr,
) -> Result<WorktreeRelativePath, WorktreeRelativePathError> {
    let path = directory.relative_path().map_or_else(
        || PathBuf::from(name),
        |directory| directory.as_path().join(name),
    );
    WorktreeRelativePath::new(path)
}

/// Returns the gap that one refused directory adds to the registration.
///
/// A path that no longer exists adds no gap. Another program may remove one
/// directory between the walk and the watch call, and the parent of that
/// directory still reports the removal.
///
/// The watch limit of the host is the one cause that the user raises, so the
/// value keeps that cause apart from every other refusal.
fn refusal(error: &notify::Error) -> WatchCoverage {
    match &error.kind {
        ErrorKind::PathNotFound => WatchCoverage::default(),
        ErrorKind::Io(failure) if failure.kind() == io::ErrorKind::NotFound => {
            WatchCoverage::default()
        }
        ErrorKind::MaxFilesWatch => WatchCoverage {
            refused: 1,
            at_limit: true,
            truncated: false,
        },
        _ => WatchCoverage {
            refused: 1,
            at_limit: false,
            truncated: false,
        },
    }
}

/// Reports whether a watch of the platform follows the path that it names.
///
/// A watch of Linux follows the directory itself. It ends with a removed
/// directory, and it stays on a renamed one under the old name. A directory
/// that returns at a path therefore needs a new watch. The event stream of
/// macOS names paths, so a directory that returns at its path is covered
/// already, and a rebuilt stream would lose the events of its rebuild.
const WATCH_FOLLOWS_PATH: bool = cfg!(target_os = "macos");

/// What the events of one window ask of the registration and of the consumer.
///
/// The platform callback fills the value, and the coalescing task takes it
/// once for each window. Both sets hold watched directories only, so the
/// number of watched directories bounds the value (D-022).
#[derive(Debug, Default, Eq, PartialEq)]
struct RegistrationChange {
    /// The directories whose listing may have changed.
    changed: BTreeSet<WorktreeDirectoryPath>,
    /// The watched directories that were removed, renamed, or changed in an
    /// unnamed way.
    ///
    /// Such a directory is gone, or it is another directory now.
    replaced: BTreeSet<WorktreeDirectoryPath>,
    /// Whether the platform lost at least one event.
    ///
    /// The lost event can be the removal of any directory, so no watch of the
    /// registration can then be trusted.
    lost: bool,
    /// Whether the window holds any event at all.
    ///
    /// A content change marks no directory, and the consumer still receives
    /// its burst.
    touched: bool,
}

impl RegistrationChange {
    /// Reports whether the window asks nothing of the registration.
    fn keeps_registration(&self) -> bool {
        !self.lost && self.changed.is_empty()
    }
}

/// The values that one registration needs, before that registration runs.
///
/// [`FileWatcher::start`] builds the value and hands it to the coalescing task,
/// which places every watch beside the terminal event loop. The value therefore
/// keeps the walk and the platform call off the path to the first frame.
struct PendingRegistration {
    /// The platform watcher, which holds no watch yet.
    watcher: RecommendedWatcher,
    /// The absolute workspace root of every watch.
    root: Arc<WorktreeRoot>,
    /// The directory names that carry no watch and produce no event.
    ignored: &'static [&'static str],
    /// The marks that the platform callback of `watcher` writes.
    marks: Arc<WatchMarks>,
    /// The owner of the watch stops a walk through this token (D-023).
    cancellation: CancellationToken,
}

/// The platform watcher and the directories that its watches already cover.
///
/// The coalescing task owns the value, so every watch call runs beside the
/// terminal event loop and never on it. The platform callback reads a copy of
/// the covered set through [`WatchMarks`], so it never waits for a watch call.
struct Registration {
    /// The absolute workspace root of every watch.
    root: Arc<WorktreeRoot>,
    /// The directory names that carry no watch and produce no event.
    ignored: &'static [&'static str],
    /// Every directory that the registration covers.
    ///
    /// The set also holds a directory that the platform refused, so one refused
    /// directory costs one attempt instead of one attempt for each burst.
    directories: BTreeSet<WorktreeDirectoryPath>,
    /// The platform watcher. Dropping it ends its callback thread.
    watcher: RecommendedWatcher,
    /// The marks of the platform callback, which read the covered set.
    marks: Arc<WatchMarks>,
    /// The owner of the watch stops a walk through this token (D-023).
    cancellation: CancellationToken,
}

impl Registration {
    /// Adds one watch for the root and for every directory that stays.
    ///
    /// Every watch covers one directory alone, so the platform adds no watch of
    /// its own below an ignored name.
    ///
    /// Returns the registration and the part of the workspace that carries no
    /// watch, so the burst that follows the registration names every gap.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::Start`] when the platform refuses the root or the
    /// batch. A refused directory below the root loses the events of that
    /// directory alone, and its parent still reports every change of the
    /// directory itself.
    fn start(pending: PendingRegistration) -> Result<(Self, WatchCoverage), WatchError> {
        let PendingRegistration {
            watcher,
            root,
            ignored,
            marks,
            cancellation,
        } = pending;
        let walk = unregistered_directories(
            &root,
            &WorktreeDirectoryPath::Root,
            ignored,
            &BTreeSet::new(),
            &cancellation,
        );
        let mut registration = Self {
            root,
            ignored,
            directories: BTreeSet::new(),
            watcher,
            marks,
            cancellation,
        };
        let mut coverage = registration
            .apply(&BTreeSet::new(), &walk.directories)
            .map_err(WatchError::Start)?;
        coverage.truncated |= walk.truncated;
        Ok((registration, coverage))
    }

    /// Returns the burst of one window, after the watches follow its changes.
    ///
    /// The call places the watch of each new directory before it returns the
    /// burst that names the parent of that directory. The consumer then reads
    /// the parent while the new watch already runs, so no change escapes both
    /// the read and the watch.
    fn absorb(&mut self, change: &RegistrationChange) -> WatchBatch {
        let mut batch = self.batch_of(change);
        if !change.keeps_registration() {
            batch.set_coverage(self.follow(change));
        }
        batch
    }

    /// Returns the burst that names every changed directory of one window.
    ///
    /// Each directory resolves against the root first. A directory that no
    /// longer stays inside the worktree names no read, and the burst reports
    /// the loss instead.
    fn batch_of(&self, change: &RegistrationChange) -> WatchBatch {
        let mut batch = WatchBatch::new(Arc::clone(&self.root));
        if change.lost {
            batch.drop_events();
        }
        for directory in &change.changed {
            match self.root.resolve_directory(directory) {
                Ok(_) => {}
                // A removed directory still names its read, which reports the
                // removal to the consumer.
                Err(WorktreeConfinementError::Access { source })
                    if source.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    batch.drop_events();
                    continue;
                }
            }
            batch.directories.insert(directory.display_path(&self.root));
        }
        batch
    }

    /// Makes the watches follow the directories that one burst changed.
    ///
    /// A watch covers one directory alone, so a directory that appeared after
    /// the last walk carries no watch and reports no change inside it. The call
    /// reads every directory that the burst named, walks each new subtree, and
    /// adds every new directory in one batch.
    ///
    /// The call first forgets each watched directory that the burst removed or
    /// renamed, together with every directory below it. A directory that
    /// returns at the same path, as after a branch switch, is then new to the
    /// walk and gets a watch again. A burst that lost events forgets every
    /// directory below the root and walks the workspace again, because the
    /// lost event can be any removal.
    ///
    /// The registration has no bound of its own (D-022). The host refuses a
    /// watch at its own limit, and the returned coverage names that refusal.
    ///
    /// A directory that disappeared between the burst and the batch produces no
    /// entry, because its read fails and its parent still reports its removal.
    ///
    /// Returns the part of this batch that carries no watch, so the burst of
    /// the same window names every gap that the batch left.
    fn follow(&mut self, change: &RegistrationChange) -> WatchCoverage {
        let mut coverage = WatchCoverage::default();
        let released = self.forget(change);
        let changed: Vec<WorktreeDirectoryPath> = if change.lost {
            vec![WorktreeDirectoryPath::Root]
        } else {
            change.changed.iter().cloned().collect()
        };
        let mut additions: Vec<WorktreeDirectoryPath> = Vec::new();
        let mut known = self.directories.clone();
        for directory in &changed {
            let walk = unregistered_directories(
                &self.root,
                directory,
                self.ignored,
                &known,
                &self.cancellation,
            );
            coverage.truncated |= walk.truncated;
            for directory in walk.directories {
                if known.insert(directory.clone()) {
                    additions.push(directory);
                }
            }
        }
        let (release, additions) = if WATCH_FOLLOWS_PATH {
            // The watch of a path covers the directory that returned there.
            let (kept, additions): (Vec<_>, Vec<_>) = additions
                .into_iter()
                .partition(|directory| released.contains(directory));
            let kept: BTreeSet<_> = kept.into_iter().collect();
            let release = released.difference(&kept).cloned().collect();
            self.directories.extend(kept);
            (release, additions)
        } else {
            (released, additions)
        };
        // A failed batch adds no directory to the set, so the next burst that
        // names the same parent tries again.
        match self.apply(&release, &additions) {
            Ok(refused) => coverage.merge(refused),
            // The platform refused the whole batch, so every directory of this
            // batch stays without a watch.
            Err(_) => coverage.refused = coverage.refused.saturating_add(additions.len()),
        }
        coverage
    }

    /// Removes each directory that the burst replaced from the covered set,
    /// with every directory below it, and returns the removed ones.
    ///
    /// The root stays. A removed root ends every watch, and the platform then
    /// reports nothing further.
    fn forget(&mut self, change: &RegistrationChange) -> BTreeSet<WorktreeDirectoryPath> {
        let mut released = BTreeSet::new();
        if change.lost {
            released = mem::take(&mut self.directories);
            if released.remove(&WorktreeDirectoryPath::Root) {
                self.directories.insert(WorktreeDirectoryPath::Root);
            }
            return released;
        }
        for path in &change.replaced {
            let WorktreeDirectoryPath::Relative(gone) = path else {
                continue;
            };
            if !self.directories.contains(path) {
                // A directory that an earlier path already released.
                continue;
            }
            self.directories.retain(|directory| {
                let below = directory
                    .relative_path()
                    .is_some_and(|held| held.as_path().starts_with(gone.as_path()));
                if below {
                    released.insert(directory.clone());
                }
                !below
            });
        }
        released
    }

    /// Applies one batch of watches and records the directories that it covers.
    ///
    /// The call first ends the watch of each directory in `release`, so a watch
    /// that stayed on a renamed directory reports nothing under the old name.
    ///
    /// The call adds every path in one batch and applies the batch once, because
    /// a platform that keeps one event stream stops that stream while the batch
    /// is open and rebuilds it on the apply. An empty batch opens no stream.
    ///
    /// Returns the directories that the platform refused, and whether the watch
    /// limit of the host caused one of those refusals. A directory that
    /// disappeared between the walk and this call names no gap.
    ///
    /// # Errors
    ///
    /// Returns the error of the root, because a root without a watch reports no
    /// change at all, and the error of the applied batch.
    fn apply(
        &mut self,
        release: &BTreeSet<WorktreeDirectoryPath>,
        directories: &[WorktreeDirectoryPath],
    ) -> Result<WatchCoverage, notify::Error> {
        // The callback knows each directory before its watch exists, and it
        // holds no lock while the platform call runs.
        self.marks.extend_watched(directories);
        let outcome = self.apply_batch(release, directories);
        self.marks.set_watched(self.directories.clone());
        outcome
    }

    fn apply_batch(
        &mut self,
        release: &BTreeSet<WorktreeDirectoryPath>,
        directories: &[WorktreeDirectoryPath],
    ) -> Result<WatchCoverage, notify::Error> {
        let mut coverage = WatchCoverage::default();
        if directories.is_empty() && release.is_empty() {
            return Ok(coverage);
        }
        // The platform already ended the watch of a removed directory, and it
        // never held the watch of a refused one. Both report an error that
        // changes nothing, so the batch continues with the paths after it.
        let mut releases: Vec<PathOp> = release
            .iter()
            .map(|directory| PathOp::unwatch(directory.display_path(&self.root)))
            .collect();
        while let Err(failure) = self.watcher.update_paths(releases) {
            if failure.origin.is_none() {
                break;
            }
            releases = failure.remaining;
        }
        let mut admitted = Vec::with_capacity(directories.len());
        let mut operations = Vec::with_capacity(directories.len());
        for directory in directories {
            if matches!(directory, WorktreeDirectoryPath::Relative(_)) {
                match self.root.resolve_directory(directory) {
                    Ok(resolved)
                        if resolved.state() == ResolvedTargetState::Existing
                            && resolved.path() == directory
                            && !resolved.followed_link() => {}
                    Ok(resolved) if resolved.state() == ResolvedTargetState::Missing => continue,
                    Ok(_)
                    | Err(WorktreeConfinementError::Escape)
                    | Err(WorktreeConfinementError::DanglingLink)
                    | Err(WorktreeConfinementError::LinkLoop)
                    | Err(WorktreeConfinementError::NotDirectory)
                    | Err(WorktreeConfinementError::Replaced)
                    | Err(WorktreeConfinementError::InvalidResolvedPath(_)) => {
                        coverage.truncated = true;
                        continue;
                    }
                    Err(WorktreeConfinementError::Access { source })
                        if source.kind() == io::ErrorKind::NotFound =>
                    {
                        continue;
                    }
                    Err(WorktreeConfinementError::Access { .. }) => {
                        coverage.refused = coverage.refused.saturating_add(1);
                        continue;
                    }
                }
            }
            let absolute = directory.display_path(&self.root);
            if absolute.to_str().is_none() {
                if matches!(directory, WorktreeDirectoryPath::Root) {
                    return Err(notify::Error::io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the watch root is not UTF-8",
                    )));
                }
                coverage.truncated = true;
                continue;
            }
            operations.push(PathOp::watch_non_recursive(absolute));
            admitted.push(directory.clone());
        }

        // The platform stops a batch at the first refused path and returns the
        // paths that it did not try. Each round therefore removes at least one
        // path, so the loop ends after at most one round for each path.
        let mut first = 0;
        while let Err(failure) = self.watcher.update_paths(operations) {
            if failure.origin.is_none() {
                return Err(failure.source);
            }
            operations = failure.remaining;
            let refused = admitted.len() - operations.len() - 1;
            if matches!(admitted[refused], WorktreeDirectoryPath::Root) {
                return Err(failure.source);
            }
            // Another program may remove one directory between the walk and
            // this call. The parent of that directory still reports the
            // removal, so that directory names no gap.
            let gap = refusal(&failure.source);
            coverage.merge(gap);
            if gap.at_limit {
                // The host refuses every later path for the same reason, so
                // the rest of the batch counts as refused without a new try.
                coverage.refused = coverage.refused.saturating_add(operations.len());
                break;
            }
            let recorded = if gap.is_complete() {
                refused
            } else {
                refused + 1
            };
            self.directories
                .extend(admitted[first..recorded].iter().cloned());
            first = refused + 1;
        }
        self.directories.extend(admitted.drain(first..));
        Ok(coverage)
    }
}

fn directory_path(root: &WorktreeRoot, path: &Path) -> Option<WorktreeDirectoryPath> {
    if path == root.as_path() {
        return Some(WorktreeDirectoryPath::Root);
    }
    let relative = path.strip_prefix(root.as_path()).ok()?;
    WorktreeRelativePath::new(relative)
        .ok()
        .map(WorktreeDirectoryPath::Relative)
}

/// Watches one directory tree and publishes coalesced bursts of its changes.
///
/// The value owns the platform watcher, its callback thread, and one
/// coalescing task. The task reads the tree once, to place its watches, and it
/// reads every directory that one burst names, to place the watches of a
/// directory that appeared after that walk. The service performs no other
/// filesystem read: it names the directories that changed and leaves every read
/// to the caller.
///
/// Every read runs inside that task, so [`FileWatcher::start`] returns before
/// the first watch exists and the consumer draws its first frame at once.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
///
/// use kvim_path::WorktreeRoot;
/// use kvim_runtime::FileWatcher;
///
/// # let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
/// #     .worker_threads(1)
/// #     .enable_all()
/// #     .build()
/// #     .unwrap();
/// tokio_runtime.block_on(async {
///     let current_dir = std::env::current_dir().unwrap();
///     let root = Arc::new(WorktreeRoot::open(current_dir).unwrap());
///     let mut watcher = FileWatcher::start(root, &["target"])
///         .expect("the root is a readable directory");
///
///     if let Some(batch) = watcher.recv().await {
///         for directory in batch.directories() {
///             println!("{} changed", directory.display());
///         }
///     }
///     watcher.shutdown().await;
/// });
/// ```
pub struct FileWatcher {
    published: Arc<Published>,
    cancellation: CancellationToken,
    /// The coalescing task, which owns the platform watcher and its watches.
    task: Option<JoinHandle<()>>,
}

/// The largest number of bursts that wait for the consumer.
///
/// Anchor (D-022): structure. A burst that arrives while one waits merges into
/// it, because a burst is a set of directories with two flags. One slot
/// therefore holds everything, and nothing is dropped at this bound.
pub const WATCH_BATCH_QUEUE_MAX: usize = 1;

/// The slot between the coalescing task and the consumer.
#[derive(Default)]
struct Published {
    state: Mutex<PublishedState>,
    /// Wakes the consumer after a burst or the end of the stream.
    wake: Notify,
}

#[derive(Default)]
struct PublishedState {
    /// The [`WATCH_BATCH_QUEUE_MAX`] waiting burst.
    waiting: Option<WatchBatch>,
    /// Whether the coalescing task ended, so no further burst can arrive.
    ended: bool,
}

impl Published {
    fn lock(&self) -> MutexGuard<'_, PublishedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Publishes one burst, merged into a burst that still waits.
    fn publish(&self, batch: WatchBatch) {
        let mut state = self.lock();
        match state.waiting.as_mut() {
            Some(waiting) => waiting.merge(batch),
            None => state.waiting = Some(batch),
        }
        drop(state);
        self.wake.notify_one();
    }

    /// Takes the waiting burst. `Err` reports the end of the stream.
    fn take(&self) -> Result<Option<WatchBatch>, StreamEnded> {
        let mut state = self.lock();
        match state.waiting.take() {
            Some(batch) => Ok(Some(batch)),
            None if state.ended => Err(StreamEnded),
            None => Ok(None),
        }
    }
}

/// The coalescing task ended and no burst waits.
struct StreamEnded;

/// Ends the published stream when the coalescing task ends, on every path.
struct StreamEnd(Arc<Published>);

impl Drop for StreamEnd {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.wake.notify_one();
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl fmt::Debug for FileWatcher {
    /// Names the service without its platform watcher, which reports nothing.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileWatcher")
            .finish_non_exhaustive()
    }
}

impl FileWatcher {
    /// Starts one watch over every directory of `root` that stays.
    ///
    /// The call reads no directory and places no watch. It starts the
    /// coalescing task, and that task walks the tree, skips a directory whose
    /// name `ignored` holds, and adds one watch for each directory that stays.
    /// The caller therefore reaches its first frame before the first watch.
    ///
    /// No watch covers the window between this call and the completed
    /// registration. The task publishes one burst of [`WatchFidelity::Dropped`]
    /// as it opens the stream, so the consumer reads the whole workspace again
    /// and a change inside the window reaches it through that read.
    ///
    /// That burst also carries the [`WatchCoverage`] of the registration. A
    /// host that refuses a watch leaves a part of the tree without a watch.
    /// The consumer reads the gap and its cause from the first published
    /// value, and it stays fully usable.
    ///
    /// `ignored` names the directory names that produce no event, such as a
    /// build output directory. The table limits the registration and the
    /// events. The platform reads no ignored subtree and holds no watch inside
    /// it. The task adds the watches of a directory that appears after the
    /// walk, so the table also limits every later registration. The filter runs
    /// inside the platform callback as well, before any mark, so an ignored
    /// subtree costs no later work.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::Start`] when the platform builds no watcher at all. A
    /// platform that refuses the registration itself ends the published stream,
    /// so [`FileWatcher::recv`] then returns `None`.
    ///
    /// # Panics
    ///
    /// Panics when no Tokio runtime is running, because the coalescing task
    /// needs one.
    pub fn start(
        root: Arc<WorktreeRoot>,
        ignored: &'static [&'static str],
    ) -> Result<Self, WatchError> {
        let marks = Arc::new(WatchMarks::default());
        let callback_root = Arc::clone(&root);
        let callback_marks = Arc::clone(&marks);
        let watcher = RecommendedWatcher::new(
            move |result: notify::Result<notify::Event>| {
                mark_notify_result(result, &callback_marks, &callback_root, ignored);
            },
            Config::default(),
        )
        .map_err(WatchError::Start)?;

        let published = Arc::new(Published::default());
        let cancellation = CancellationToken::new();
        let task = tokio::spawn(watch(
            Arc::clone(&published),
            PendingRegistration {
                watcher,
                root,
                ignored,
                marks,
                cancellation: cancellation.clone(),
            },
        ));
        Ok(Self {
            published,
            cancellation,
            task: Some(task),
        })
    }

    /// Waits for the next coalesced burst.
    ///
    /// The call is cancel safe, so the terminal event loop may use it inside its
    /// own `select` beside the terminal event stream. A burst stays in its slot
    /// until this call returns it.
    ///
    /// Returns `None` after the coalescing task ended, which happens when the
    /// platform refused the registration and after a shutdown. No further burst
    /// can arrive, so a consumer that reads `None` while it runs must report
    /// that no watcher observes the workspace.
    pub async fn recv(&mut self) -> Option<WatchBatch> {
        loop {
            match self.published.take() {
                Ok(Some(batch)) => return Some(batch),
                Ok(None) => self.published.wake.notified().await,
                Err(StreamEnded) => return None,
            }
        }
    }

    /// Stops the watch and waits for the coalescing task to finish.
    ///
    /// The operation consumes the value, so no caller can read after it. The
    /// coalescing task owns the platform watcher and drops it as it ends, which
    /// ends the platform callback thread. The call therefore returns only after
    /// no further event can reach the task.
    ///
    /// A shutdown during a registration waits for the blocking thread, because
    /// that thread holds the platform watcher until it returns. The walk reads
    /// the cancellation before each directory, so it ends after the read that
    /// runs at this moment (D-023).
    pub async fn shutdown(mut self) {
        self.cancellation.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

/// Places every watch of the workspace and then publishes its bursts.
///
/// The coalescing task performs the registration itself, so
/// [`FileWatcher::start`] returns before the first watch exists and the consumer
/// draws its first frame at once.
///
/// No watch covers the window between the start and the completed registration.
/// The task therefore opens the stream with one burst of
/// [`WatchFidelity::Dropped`], which asks the consumer to read the whole
/// workspace again. The burst follows the registration, so every change after
/// it reaches a watch, and a change inside the window reaches the consumer
/// through that read.
///
/// The opening burst also carries the [`WatchCoverage`] of the registration,
/// so a registration that covers a part of the workspace reaches the consumer
/// with the first published value, before any change of the user. Every later
/// burst carries the coverage of its own batch, so a later registration reports
/// its gap as well.
///
/// A registration that the platform refuses ends the task, which ends the
/// published stream. The consumer then reports that no watcher runs.
async fn watch(published: Arc<Published>, pending: PendingRegistration) {
    // The guard drops after the registration, and so after the platform
    // watcher. The consumer reads the end of the stream after the callback
    // thread ended.
    let _end = StreamEnd(Arc::clone(&published));
    let marks = Arc::clone(&pending.marks);
    let cancellation = pending.cancellation.clone();
    let Some((registration, coverage)) = register(pending).await else {
        return;
    };
    let mut opening = WatchBatch::new(Arc::clone(&registration.root));
    opening.drop_events();
    opening.set_coverage(coverage);
    published.publish(opening);
    coalesce(&marks, &published, &cancellation, registration).await;
}

/// Walks the workspace once and places the watch of every directory that stays.
///
/// The walk and the platform call both block, so they run on a blocking thread.
/// The terminal event loop performs neither, and the caller of
/// [`FileWatcher::start`] waits for neither.
///
/// Returns the registration and the part of the workspace that carries no
/// watch, so the burst that opens the stream names every gap of the first walk.
///
/// Returns `None` when the platform refuses the root, when the blocking thread
/// ends without a value, and after a cancellation. Every path drops the platform
/// watcher, which ends its callback thread.
///
/// The call waits for the blocking thread even after a cancellation, because
/// that thread holds the platform watcher until it returns. A shutdown during
/// the registration therefore still ends the callback thread.
async fn register(pending: PendingRegistration) -> Option<(Registration, WatchCoverage)> {
    let cancellation = pending.cancellation.clone();
    let started = task::spawn_blocking(move || Registration::start(pending));
    let Ok(outcome) = started.await else {
        // The blocking thread ended without a value, which drops the platform
        // watcher, so no event can reach the marks.
        return None;
    };
    let (registration, coverage) = outcome.ok()?;
    if cancellation.is_cancelled() {
        // The caller stopped the watch while the registration ran, so the
        // registration drops here and its watches end with it.
        return None;
    }
    Some((registration, coverage))
}

/// Publishes the marks of one window as one burst.
///
/// The first mark opens a window of [`WATCH_COALESCE_WINDOW`]. The window ends
/// by its time alone, so a program that writes without pause produces one
/// burst for each window and no bound of events is needed (D-022).
///
/// The task also owns the registration, so it adds the watches of a directory
/// that appeared after the start, and it ends the watches of a directory that
/// is gone. It adds them before it publishes the burst that named the parent
/// of that directory. The burst carries the coverage of that batch, so a later
/// registration that the host refuses reaches the consumer as the first one
/// does.
async fn coalesce(
    marks: &WatchMarks,
    published: &Published,
    cancellation: &CancellationToken,
    mut registration: Registration,
) {
    loop {
        tokio::select! {
            () = marks.wake.notified() => {}
            () = cancellation.cancelled() => return,
        }
        tokio::select! {
            () = sleep(WATCH_COALESCE_WINDOW) => {}
            () = cancellation.cancelled() => return,
        }
        let change = marks.take();
        if !change.touched {
            // The wake belongs to a mark that the window before already took.
            continue;
        }
        // The resolution, the walk, and the platform call all block, so they
        // run on a blocking thread. The terminal event loop performs none.
        let Ok((next, batch)) = task::spawn_blocking(move || {
            let batch = registration.absorb(&change);
            (registration, batch)
        })
        .await
        else {
            // The blocking thread ended without a value, which drops the
            // platform watcher, so no further event can reach this task.
            return;
        };
        registration = next;
        published.publish(batch);
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
