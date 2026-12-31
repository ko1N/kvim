use super::*;

use notify::event::{EventKind, ModifyKind, RenameMode};
use tokio::sync::Mutex;

/// The generated directory names that a workspace watch ignores.
const IGNORED: [&str; 5] = [".direnv", ".git", "__pycache__", "node_modules", "target"];

/// The gate that gives one test the platform watcher of the whole process.
///
/// A platform watcher costs one event stream, and `notify` rebuilds that whole
/// stream for every batch of paths. The host serializes those rebuilds, and one
/// of them needs about half a second on macOS. Ten tests that register at the
/// same time therefore pay ten of those latencies one after the other, and the
/// last of them waits longer. That is why the watcher tests failed under the
/// default thread count while every one of them passed alone.
///
/// The gate hands the resource to one test at a time, so each registration
/// costs its own latency. A test waits for its event without a time window, and
/// the nextest kill time stops a hung one. The gate costs almost no
/// wall-clock time, because the host already performs this work one stream at a
/// time. Every test that builds a platform watcher takes the gate first, so the
/// guard drops after the watcher of that test.
///
/// The gate is a Tokio mutex, because an asynchronous test holds it across an
/// await, and it needs no poison recovery: a test that panics under the gate
/// releases it for the next one.
static PLATFORM_WATCHER: Mutex<()> = Mutex::const_new(());

/// One temporary directory tree that disappears with the test.
///
/// The crate holds its own helper, because a watcher test may not depend on
/// a crate above this layer. See `docs/architecture.md`.
struct TempTree {
    /// The canonical directory that holds every file of one test.
    path: PathBuf,
}

impl TempTree {
    /// Creates one empty tree under the temporary directory of the system.
    ///
    /// The path is always canonical, because a platform event names the
    /// canonical path. A host that reaches its temporary directory through
    /// a link, as macOS does with `/tmp`, would otherwise place every event
    /// outside the watched root.
    fn new(label: &str) -> Self {
        let path = tempfile::Builder::new()
            .prefix(&format!("kvim-watch-{label}-"))
            .tempdir()
            .expect("the temporary directory is writable")
            .keep();
        let path = fs::canonicalize(&path).expect("the new directory exists");
        Self { path }
    }

    /// Creates one directory, and every directory above it, inside the tree.
    fn dir(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(&path).expect("the temporary directory is writable");
        path
    }

    /// Writes one file, and every directory above it, inside the tree.
    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the temporary directory is writable");
        }
        fs::write(&path, content).expect("the temporary directory is writable");
        path
    }

    fn root(&self) -> Arc<WorktreeRoot> {
        Arc::new(WorktreeRoot::open(&self.path).expect("the temporary root exists"))
    }

    /// Returns the watched directories below the root, in ascending order.
    ///
    /// The root itself carries the empty name, so a caller reads the whole
    /// registration from one list.
    fn watched(&self) -> Vec<String> {
        self.unregistered(&BTreeSet::new())
    }

    /// Returns one complete walk of the root, with its truncation.
    fn walk(&self, registered: &BTreeSet<WorktreeDirectoryPath>) -> WalkOutcome {
        let root = self.root();
        unregistered_directories(
            &root,
            &WorktreeDirectoryPath::Root,
            &IGNORED,
            registered,
            &CancellationToken::new(),
        )
    }

    /// Returns the directories that one walk of the root would still add.
    ///
    /// The names are relative to the root, and the root itself carries the
    /// empty name, so a caller reads the whole addition from one list.
    fn unregistered(&self, registered: &BTreeSet<WorktreeDirectoryPath>) -> Vec<String> {
        let root = self.root();
        let mut names: Vec<String> = self
            .walk(registered)
            .directories
            .iter()
            .map(|path| {
                path.display_path(&root)
                    .strip_prefix(&self.path)
                    .expect("every watched directory lies below the root")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempTree {
    /// Removes the tree, so no test leaves a directory behind.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Starts one watcher and waits for the burst that opens its stream.
///
/// The registration runs after the start, so the first burst always reports
/// the window that no watch covered. The wait also proves that every watch
/// stands before the caller changes one file.
async fn started(root: &Path) -> FileWatcher {
    let (watcher, _) = opened(root).await;
    watcher
}

/// Starts one watcher and returns it with the burst that opens its stream.
///
/// The registration runs after the start, so the first burst always reports
/// the window that no watch covered and the coverage of that registration.
/// The wait also proves that every watch stands before the caller changes
/// one file.
async fn opened(root: &Path) -> (FileWatcher, WatchBatch) {
    let root = Arc::new(WorktreeRoot::open(root).expect("the test root exists"));
    let mut watcher =
        FileWatcher::start(root, &IGNORED).expect("the start accepts an absolute root");
    let opening = watcher
        .recv()
        .await
        .expect("the task opens the stream with one burst");
    assert_eq!(
        opening.fidelity(),
        WatchFidelity::Dropped,
        "no watch covered the window between the start and the registration"
    );
    assert!(
        opening.directories().is_empty(),
        "the opening burst names no directory, so the consumer reads every one of them"
    );
    (watcher, opening)
}

/// Returns one chain of `levels` directories, each below the one before it.
fn chain(levels: usize) -> String {
    let mut name = String::from("d0");
    for level in 1..levels {
        name.push_str(&format!("/d{level}"));
    }
    name
}

fn event(path: &str, kind: WatchKind) -> WatchEvent {
    let root = Arc::new(
        WorktreeRoot::open(std::env::current_dir().expect("the test process has a directory"))
            .expect("the repository root exists"),
    );
    let relative = path
        .strip_prefix("/work/")
        .expect("the test path uses /work");
    WatchEvent::new(Arc::clone(&root), root.as_path().join(relative), kind)
        .expect("the event lies below its root")
}

fn event_directory(path: &str) -> PathBuf {
    let root =
        WorktreeRoot::open(std::env::current_dir().expect("the test process has a directory"))
            .expect("the repository root exists");
    root.as_path()
        .join(path.strip_prefix("/work/").unwrap_or(path))
}

#[test]
fn each_entry_change_except_a_modification_asks_for_the_read_of_its_directory() {
    for (kind, read) in [
        (WatchKind::Created, true),
        (WatchKind::Removed, true),
        (WatchKind::Unknown, true),
        (WatchKind::Modified, false),
    ] {
        let mut batch = WatchBatch::default();
        batch.push(&event("/work/src/main.rs", kind));
        let expected = if read {
            vec![event_directory("src")]
        } else {
            Vec::new()
        };
        assert_eq!(batch.directories(), expected, "{kind:?}");
    }
}

#[test]
fn a_renamed_entry_asks_for_both_directories_that_it_touched() {
    let mut batch = WatchBatch::default();
    batch.push(&event("/work/src/old.rs", WatchKind::Renamed));
    batch.push(&event("/work/docs/new.rs", WatchKind::Renamed));
    assert_eq!(
        batch.directories(),
        [event_directory("docs"), event_directory("src")]
    );
}

#[test]
fn one_burst_of_many_events_names_each_directory_once() {
    let mut batch = WatchBatch::default();
    for index in 0..4096 {
        batch.push(&event(
            &format!("/work/src/file{index}.rs"),
            WatchKind::Created,
        ));
    }
    assert_eq!(batch.directories(), [event_directory("src")]);
    assert_eq!(batch.fidelity(), WatchFidelity::Complete);
}

#[test]
fn a_burst_names_every_directory_without_a_bound() {
    // The removed bound was 64 directories. A burst above it dropped events.
    let mut batch = WatchBatch::default();
    for index in 0..200 {
        batch.push(&event(
            &format!("/work/dir{index}/file.rs"),
            WatchKind::Created,
        ));
    }
    assert_eq!(batch.directories().len(), 200);
    assert_eq!(batch.fidelity(), WatchFidelity::Complete);
}

#[test]
fn a_new_burst_merges_into_the_waiting_burst() {
    let published = Published::default();
    let mut first = WatchBatch::default();
    first.push(&event("/work/src/a.rs", WatchKind::Created));
    let mut second = WatchBatch::default();
    second.push(&event("/work/docs/b.md", WatchKind::Removed));
    second.drop_events();
    second.set_coverage(WatchCoverage {
        refused: 2,
        at_limit: true,
        truncated: false,
    });

    published.publish(first);
    published.publish(second);

    let Ok(Some(merged)) = published.take() else {
        panic!("the slot holds the merged burst");
    };
    assert_eq!(
        merged.directories(),
        [event_directory("/work/docs"), event_directory("/work/src")],
        "the slot of one burst loses no directory"
    );
    assert_eq!(merged.fidelity(), WatchFidelity::Dropped);
    assert_eq!(merged.coverage().refused, 2);
    assert!(merged.coverage().at_limit);
    assert!(
        matches!(published.take(), Ok(None)),
        "{WATCH_BATCH_QUEUE_MAX} burst waited"
    );
}

#[test]
fn an_ignored_directory_name_keeps_every_path_below_it_out() {
    let root = Path::new("/work");
    assert!(is_ignored(
        root,
        Path::new("/work/target/debug/kvim"),
        &IGNORED
    ));
    assert!(is_ignored(root, Path::new("/work/.git/index"), &IGNORED));
    assert!(is_ignored(
        root,
        Path::new("/work/src/node_modules/left-pad/index.js"),
        &IGNORED
    ));
    assert!(!is_ignored(root, Path::new("/work/src/main.rs"), &IGNORED));
}

#[test]
fn a_root_that_carries_an_ignored_name_still_reports_its_own_entries() {
    let root = Path::new("/home/reader/target");
    assert!(!is_ignored(
        root,
        Path::new("/home/reader/target/main.rs"),
        &IGNORED
    ));
    assert!(is_ignored(
        root,
        Path::new("/home/reader/target/target/debug"),
        &IGNORED
    ));
}

#[test]
fn a_path_outside_the_watched_root_never_reaches_a_burst() {
    assert!(is_ignored(
        Path::new("/work"),
        Path::new("/other/main.rs"),
        &IGNORED
    ));
}

#[test]
fn a_read_of_one_entry_produces_no_event() {
    use notify::event::AccessKind;

    assert_eq!(classify(EventKind::Access(AccessKind::Read), 0), None);
}

#[test]
fn an_outside_platform_event_is_rejected_by_its_root() {
    let tree = TempTree::new("outside-event");
    let other = TempTree::new("outside-event-other");
    let error = WatchEvent::new(tree.root(), other.path.join("main.rs"), WatchKind::Created)
        .expect_err("an event of another root is rejected");
    assert!(matches!(error, WatchEventError::OutsideRoot));
}

#[test]
fn one_batch_drops_an_event_from_another_root() {
    let first = TempTree::new("event-root-first");
    let second = TempTree::new("event-root-second");
    first.dir("src");
    second.dir("src");
    let first_event = WatchEvent::new(
        first.root(),
        first.path.join("src/main.rs"),
        WatchKind::Created,
    )
    .expect("the first event lies below its root");
    let second_event = WatchEvent::new(
        second.root(),
        second.path.join("src/main.rs"),
        WatchKind::Created,
    )
    .expect("the second event lies below its root");

    let mut batch = WatchBatch::default();
    batch.push(&first_event);
    batch.push(&second_event);

    assert_eq!(batch.directories(), [first.path.join("src")]);
    assert_eq!(batch.fidelity(), WatchFidelity::Dropped);
    assert_eq!(
        batch.root().map(WorktreeRoot::as_path),
        Some(first.path.as_path())
    );
}

#[test]
fn an_event_outside_the_root_marks_the_burst_as_lost() {
    let first = TempTree::new("raw-event-root");
    let second = TempTree::new("raw-event-other");
    let marks = WatchMarks::default();

    mark_notify_result(
        Ok(
            notify::Event::new(EventKind::Create(notify::event::CreateKind::Any))
                .add_path(second.path.join("main.rs")),
        ),
        &marks,
        &first.root(),
        &[],
    );

    let change = marks.take();
    assert!(change.changed.is_empty());
    assert!(change.lost);
    let batch = registered(&first).absorb(&change);
    assert!(batch.directories().is_empty());
    assert_eq!(batch.fidelity(), WatchFidelity::Dropped);
}

#[cfg(unix)]
#[test]
fn a_contained_symlink_event_refreshes_its_lexical_parent() {
    let tree = TempTree::new("symlink-event");
    tree.dir("target");
    tree.dir("links");
    std::os::unix::fs::symlink("../target", tree.path.join("links/alias"))
        .expect("the temporary directory supports links");

    let event = WatchEvent::new(
        tree.root(),
        tree.path.join("links/alias"),
        WatchKind::Created,
    )
    .expect("the link target remains contained");
    let mut batch = WatchBatch::default();
    batch.push(&event);

    assert_eq!(event.path, tree.path.join("links/alias"));
    assert_eq!(batch.directories(), [tree.path.join("links")]);
}

/// Returns the request of one burst that changed the listing of `directories`.
fn changed(tree: &TempTree, directories: &[&Path]) -> RegistrationChange {
    let root = tree.root();
    RegistrationChange {
        changed: directories
            .iter()
            .map(|path| directory_path(&root, path).expect("the fixture lies below the root"))
            .collect(),
        touched: true,
        ..RegistrationChange::default()
    }
}

/// Returns the values of one registration with a watcher that reports nothing.
fn pending(root: Arc<WorktreeRoot>) -> PendingRegistration {
    let watcher = RecommendedWatcher::new(|_: notify::Result<notify::Event>| {}, Config::default())
        .expect("the platform builds one watcher");
    PendingRegistration {
        watcher,
        root,
        ignored: &IGNORED,
        marks: Arc::new(WatchMarks::default()),
        cancellation: CancellationToken::new(),
    }
}

/// Returns one platform event of `kind` for `path`.
fn platform_event(kind: EventKind, path: PathBuf) -> notify::Result<notify::Event> {
    Ok(notify::Event::new(kind).add_path(path))
}

/// Returns one registration over a tree, with a platform watcher that reports
/// nothing.
fn registered(tree: &TempTree) -> Registration {
    let (registration, coverage) =
        Registration::start(pending(tree.root())).expect("the platform watches a readable root");
    assert!(coverage.is_complete());
    registration
}

/// Returns the directory below the root that one registration can hold.
fn relative(path: &str) -> WorktreeDirectoryPath {
    WorktreeDirectoryPath::Relative(
        WorktreeRelativePath::new(path).expect("the fixture path is valid"),
    )
}

#[test]
fn a_lost_event_report_of_the_platform_marks_the_burst_as_lost() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("rescan");
    let marks = WatchMarks::default();

    // Linux reports a full kernel queue as this event, without a path.
    mark_notify_result(
        Ok(notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)),
        &marks,
        &tree.root(),
        &IGNORED,
    );

    let change = marks.take();
    assert!(change.touched, "the callback wakes the coalescer");
    assert!(change.lost, "the registration walks the workspace again");
    let batch = registered(&tree).absorb(&change);
    assert_eq!(batch.fidelity(), WatchFidelity::Dropped);
    assert!(!marks.take().touched, "the task took every mark");
}

#[test]
fn the_marks_name_the_changed_directories_and_the_replaced_watched_ones() {
    let tree = TempTree::new("marks");
    let root = tree.root();
    let marks = WatchMarks::default();
    marks.set_watched(
        [
            WorktreeDirectoryPath::Root,
            relative("src"),
            relative("src/tui"),
        ]
        .into(),
    );
    let remove = EventKind::Remove(notify::event::RemoveKind::Any);
    let create = EventKind::Create(notify::event::CreateKind::Any);
    let modify = EventKind::Modify(ModifyKind::Any);

    mark_notify_result(
        platform_event(modify, tree.path.join("lib/a.rs")),
        &marks,
        &root,
        &IGNORED,
    );
    let content = marks.take();
    assert!(
        content.touched,
        "a content change still publishes one burst"
    );
    assert!(
        content.keeps_registration(),
        "a content change names no directory"
    );

    mark_notify_result(
        platform_event(remove, tree.path.join("src/tui")),
        &marks,
        &root,
        &IGNORED,
    );
    mark_notify_result(
        platform_event(remove, tree.path.join("src/main.rs")),
        &marks,
        &root,
        &IGNORED,
    );
    mark_notify_result(
        platform_event(create, tree.path.join("docs/new")),
        &marks,
        &root,
        &IGNORED,
    );
    mark_notify_result(
        platform_event(create, tree.path.join("target/x")),
        &marks,
        &root,
        &IGNORED,
    );
    let change = marks.take();

    assert!(!change.lost);
    assert_eq!(
        change.changed,
        [relative("docs"), relative("src")].into(),
        "an ignored path marks nothing"
    );
    assert_eq!(
        change.replaced,
        [relative("src/tui")].into(),
        "a removed file and a created path replace no watched directory"
    );
}

#[test]
fn many_events_of_one_window_leave_one_mark_for_each_directory() {
    // The removed bounds were a queue of 1,024 events and 4,096 events for
    // each burst. Events above them were dropped and forced a full rescan.
    let tree = TempTree::new("mark-set");
    let root = tree.root();
    let marks = WatchMarks::default();
    let create = EventKind::Create(notify::event::CreateKind::Any);

    for index in 0..10_000 {
        let path = tree.path.join(format!("d{}/f{index}", index % 3));
        mark_notify_result(platform_event(create, path), &marks, &root, &IGNORED);
    }

    let change = marks.take();
    assert!(!change.lost, "no event is dropped");
    assert_eq!(change.changed.len(), 3);
    assert!(change.replaced.is_empty());
}

#[test]
fn a_removed_root_marks_the_burst_as_lost() {
    let tree = TempTree::new("root-gone");
    let marks = WatchMarks::default();
    marks.set_watched([WorktreeDirectoryPath::Root].into());

    mark_notify_result(
        platform_event(
            EventKind::Remove(notify::event::RemoveKind::Any),
            tree.path.clone(),
        ),
        &marks,
        &tree.root(),
        &IGNORED,
    );

    let change = marks.take();
    assert!(change.lost, "the directory above the root names no read");
    assert!(change.changed.is_empty());
}

#[test]
fn a_removed_directory_leaves_the_registration_with_its_subtree() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("forget");
    let gone = tree.dir("src/tui");
    tree.dir("src/tui/render");
    tree.dir("src/tuition");
    let mut registration = registered(&tree);
    assert_eq!(registration.directories.len(), 5);

    fs::remove_dir_all(&gone).expect("the directory is removable");
    let mut change = changed(&tree, &[&tree.path.join("src")]);
    change.replaced.insert(relative("src/tui"));
    let coverage = registration.follow(&change);

    assert!(coverage.is_complete());
    assert_eq!(
        registration.directories,
        [
            WorktreeDirectoryPath::Root,
            relative("src"),
            relative("src/tuition")
        ]
        .into_iter()
        .collect(),
        "the set loses the directory and each directory below it, and no other one"
    );
}

#[test]
fn a_burst_that_lost_events_walks_the_whole_workspace_again() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("lost");
    let gone = tree.dir("src/old");
    let mut registration = registered(&tree);
    // The platform lost the events of both changes.
    fs::remove_dir_all(&gone).expect("the directory is removable");
    tree.dir("docs/new");

    let coverage = registration.follow(&RegistrationChange {
        lost: true,
        ..RegistrationChange::default()
    });

    assert!(coverage.is_complete());
    assert_eq!(
        registration.directories,
        [
            WorktreeDirectoryPath::Root,
            relative("docs"),
            relative("docs/new"),
            relative("src")
        ]
        .into_iter()
        .collect()
    );
}

/// Waits for bursts until one names `directory`.
async fn burst_of(watcher: &mut FileWatcher, directory: &Path) {
    loop {
        let batch = watcher
            .recv()
            .await
            .expect("the coalescing task publishes the burst");
        if batch.directories().iter().any(|named| named == directory) {
            return;
        }
    }
}

#[tokio::test]
async fn a_directory_that_is_removed_and_created_again_reports_a_change_inside_it() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("recreated");
    let directory = tree.dir("src/tui");
    let src = tree.path.join("src");
    let mut watcher = started(&tree.path).await;

    fs::remove_dir_all(&directory).expect("the directory is removable");
    burst_of(&mut watcher, &src).await;
    tree.dir("src/tui");
    burst_of(&mut watcher, &src).await;

    tree.file("src/tui/render.rs", "\n");
    burst_of(&mut watcher, &directory).await;
    watcher.shutdown().await;
}

#[tokio::test]
async fn a_renamed_directory_reports_a_change_under_its_new_name() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("renamed");
    let old = tree.dir("src/old");
    let new = tree.path.join("src/new");
    let src = tree.path.join("src");
    let mut watcher = started(&tree.path).await;

    fs::rename(&old, &new).expect("the directory is renamable");
    burst_of(&mut watcher, &src).await;

    tree.file("src/new/render.rs", "\n");
    burst_of(&mut watcher, &new).await;
    watcher.shutdown().await;
}

#[test]
fn a_callback_error_marks_the_burst_as_lost() {
    let tree = TempTree::new("callback-error");
    let marks = WatchMarks::default();

    mark_notify_result(
        Err(notify::Error::new(ErrorKind::MaxFilesWatch)),
        &marks,
        &tree.root(),
        &IGNORED,
    );

    let change = marks.take();
    assert!(change.touched && change.lost);
}

#[test]
fn the_registration_adds_no_watch_below_an_ignored_name() {
    let tree = TempTree::new("ignored");
    tree.file("src/main.rs", "fn main() {}\n");
    tree.dir("src/tui");
    tree.dir("target/debug/build/kvim");
    tree.dir(".git/objects/ab");
    tree.dir("node_modules/left-pad");
    tree.dir("crates/kvim-runtime/src");

    assert_eq!(
        tree.watched(),
        vec![
            "",
            "crates",
            "crates/kvim-runtime",
            "crates/kvim-runtime/src",
            "src",
            "src/tui",
        ],
        "the root and every kept directory carry one watch, and no ignored name does"
    );
}

#[cfg(unix)]
#[test]
fn the_registration_never_follows_a_directory_link() {
    let tree = TempTree::new("directory-link");
    tree.dir("real/inner");
    std::os::unix::fs::symlink("real", tree.path.join("alias"))
        .expect("the temporary directory supports links");

    let watched = tree.watched();
    assert_eq!(watched, vec!["", "real", "real/inner"]);
    assert!(!watched.iter().any(|path| path.starts_with("alias")));
}

#[cfg(unix)]
#[test]
fn a_confinement_skipped_directory_remains_unregistered() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("registration-confinement-skip");
    let outside = TempTree::new("registration-confinement-skip-outside");
    std::os::unix::fs::symlink(&outside.path, tree.path.join("escape"))
        .expect("the temporary directory supports links");
    let (mut registration, _) =
        Registration::start(pending(tree.root())).expect("the platform watches the root");
    let escaped = WorktreeDirectoryPath::Relative(
        WorktreeRelativePath::new("escape").expect("the fixture path is valid"),
    );

    let coverage = registration
        .apply(&BTreeSet::new(), std::slice::from_ref(&escaped))
        .expect("a skipped descendant keeps the root registration");

    assert!(coverage.truncated);
    assert!(!registration.directories.contains(&escaped));
}

#[cfg(unix)]
#[test]
fn a_non_utf8_descendant_is_reported_and_remains_retryable() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("registration-non-utf8-child");
    let name = OsString::from_vec(vec![0xff]);
    if fs::create_dir(tree.path.join(&name)).is_err() {
        // Some macOS filesystems reject non-UTF-8 names before registration.
        return;
    }

    let (registration, coverage) =
        Registration::start(pending(tree.root())).expect("the UTF-8 root remains watchable");

    assert!(coverage.truncated);
    assert_eq!(
        registration.directories,
        [WorktreeDirectoryPath::Root].into()
    );
}

#[cfg(unix)]
#[test]
fn a_non_utf8_root_returns_the_typed_start_failure() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let parent = TempTree::new("registration-non-utf8-root");
    let path = parent.path.join(OsString::from_vec(vec![0xff]));
    if fs::create_dir(&path).is_err() {
        // Some macOS filesystems reject non-UTF-8 names before registration.
        return;
    }
    let root = Arc::new(WorktreeRoot::open(&path).expect("the root capability opens"));

    let Err(error) = Registration::start(pending(root)) else {
        panic!("notify receives no non-UTF-8 root path");
    };

    assert!(matches!(error, WatchError::Start(_)));
}

#[test]
fn a_root_that_carries_an_ignored_name_still_watches_itself() {
    let tree = TempTree::new("target");
    tree.dir("src");
    tree.dir("target");

    assert_eq!(tree.watched(), vec!["", "src"]);
}

#[test]
fn the_registration_reaches_a_directory_below_the_former_depth_bound() {
    // The removed bound was 16 levels. A deeper directory had no watch.
    let tree = TempTree::new("deep");
    tree.dir(&chain(40));

    let walk = tree.walk(&BTreeSet::new());

    assert_eq!(walk.directories.len(), 41, "the root and each of 40 levels");
    assert!(!walk.truncated);
}

#[test]
fn the_registration_reports_a_directory_that_the_path_bound_refuses() {
    // 16 components of 255 bytes hold 4,095 bytes with their separators. The
    // 17th passes `WORKTREE_PATH_BYTES_MAX`, which is the bound of the walk.
    let tree = TempTree::new("path-bound");
    let name = "n".repeat(255);
    let root = tree.root();
    let mut directory = root
        .directory()
        .open_dir(".")
        .expect("the root directory opens");
    for _ in 0..17 {
        directory
            .create_dir(&name)
            .expect("one component fits the name bound");
        directory = directory.open_dir(&name).expect("the new directory opens");
    }

    let walk = tree.walk(&BTreeSet::new());

    assert_eq!(walk.directories.len(), 17, "the root and 16 levels");
    assert!(walk.truncated, "the refused directory is a reported gap");
}

#[test]
fn a_cancelled_walk_reads_no_directory() {
    let tree = TempTree::new("cancelled-walk");
    tree.dir("src/tui");
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let walk = unregistered_directories(
        &tree.root(),
        &WorktreeDirectoryPath::Root,
        &IGNORED,
        &BTreeSet::new(),
        &cancellation,
    );

    assert_eq!(walk.directories, [WorktreeDirectoryPath::Root]);
}

#[test]
fn a_later_walk_adds_only_the_directories_that_the_registration_misses() {
    let tree = TempTree::new("registered");
    tree.dir("src/tui/render");
    tree.dir("target/debug");
    tree.dir("docs");
    let registered: BTreeSet<WorktreeDirectoryPath> = [
        WorktreeDirectoryPath::Root,
        WorktreeDirectoryPath::Relative(
            WorktreeRelativePath::new("src").expect("the fixture path is valid"),
        ),
        WorktreeDirectoryPath::Relative(
            WorktreeRelativePath::new("src/tui").expect("the fixture path is valid"),
        ),
    ]
    .into_iter()
    .collect();

    assert_eq!(
        tree.unregistered(&registered),
        vec!["docs"],
        "a registered directory reports its own new entries, and an ignored name reports none"
    );
}

#[test]
fn a_walk_that_starts_above_the_root_adds_no_watch() {
    let tree = TempTree::new("above-root");
    let above = tree
        .path
        .parent()
        .expect("the tree lies below the temporary directory");

    assert!(
        directory_path(&tree.root(), above).is_none(),
        "a removed root names the directory above it, which no watch covers"
    );
}

#[test]
fn a_repeated_addition_of_one_directory_changes_no_watch() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("repeat");
    tree.dir("src");
    let (mut registration, coverage) =
        Registration::start(pending(tree.root())).expect("the platform watches a readable root");
    assert!(
        coverage.is_complete(),
        "the platform watches every directory of a small readable tree"
    );
    let registered = registration.directories.clone();
    assert_eq!(
        registered.len(),
        2,
        "the root and `src` carry one watch each"
    );

    let coverage = registration.follow(&changed(&tree, &[&tree.path]));

    assert!(
        coverage.is_complete(),
        "the batch stays empty, so it refuses nothing"
    );
    assert_eq!(
        registration.directories, registered,
        "the set holds every watched directory, so the batch stays empty and no stream rebuilds"
    );
}

#[test]
fn overlapping_changed_directories_add_each_new_watch_once() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("overlapping-additions");
    tree.dir("src");
    let (mut registration, coverage) =
        Registration::start(pending(tree.root())).expect("the platform watches a readable root");
    assert!(coverage.is_complete());
    let nested = tree.dir("src/new/inner");
    let new = nested.parent().expect("the nested directory has a parent");
    let src = new.parent().expect("the new directory has a parent");

    let coverage = registration.follow(&changed(&tree, &[src, new]));

    assert!(coverage.is_complete());
    assert_eq!(
        registration.directories.len(),
        4,
        "the root, src, new, and inner directories each hold one watch"
    );
}

#[test]
#[cfg(unix)]
fn an_unreadable_directory_keeps_the_rest_of_the_registration() {
    use std::os::unix::fs::PermissionsExt;

    let tree = TempTree::new("unreadable");
    tree.dir("src");
    let locked = tree.dir("locked/inner");
    let locked = locked
        .parent()
        .expect("the created directory lies below the root")
        .to_path_buf();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))
        .expect("the temporary directory is writable");
    let readable = fs::read_dir(&locked).is_ok();
    let watched = tree.watched();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))
        .expect("the temporary directory is writable");

    if readable {
        // A process that ignores the mode, such as one that runs as the
        // superuser, proves nothing about an unreadable directory.
        return;
    }
    assert_eq!(
        watched,
        vec!["", "locked", "src"],
        "the unreadable directory keeps its own watch and loses its subtree"
    );
}

#[tokio::test]
async fn a_change_of_one_watched_file_reaches_one_burst() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("events");
    tree.file("src/main.rs", "fn main() {}\n");
    tree.dir("target/debug");
    let mut watcher = started(&tree.path).await;

    // The ignored write reaches no queue, and the kept write does.
    tree.file("target/debug/kvim", "\n");
    tree.file("src/lib.rs", "\n");

    let batch = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = batch.directories();
    assert!(
        directories.contains(&tree.path.join("src")),
        "the burst names the watched src directory; got {directories:?}"
    );
    let target = tree.path.join("target");
    assert!(
        !directories
            .iter()
            .any(|directory| directory.starts_with(&target)),
        "the ignored target subtree names no changed directory; got {directories:?}"
    );
    watcher.shutdown().await;
}

#[tokio::test]
async fn a_change_of_one_root_entry_reaches_one_burst() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("root-events");
    let mut watcher = started(&tree.path).await;

    tree.file("README.md", "\n");

    let batch = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = batch.directories();
    assert!(
        directories.contains(&tree.path),
        "the burst names the workspace root; got {directories:?}"
    );
    watcher.shutdown().await;
}

#[tokio::test]
async fn a_directory_that_appears_after_the_walk_reports_a_change_inside_it() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("new-directory-events");
    tree.dir("src");
    let mut watcher = started(&tree.path).await;

    tree.dir("src/tui");
    let created = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = created.directories();
    assert!(
        directories.contains(&tree.path.join("src")),
        "the new-directory burst names src; got {directories:?}"
    );

    tree.file("src/tui/render.rs", "\n");

    let batch = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = batch.directories();
    assert!(
        directories.contains(&tree.path.join("src/tui")),
        "the directory that appeared after the walk carries its own watch; got {directories:?}"
    );
    watcher.shutdown().await;
}

#[tokio::test]
async fn an_ignored_directory_that_appears_after_the_walk_still_carries_no_watch() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("new-ignored");
    let mut watcher = started(&tree.path).await;
    let target = tree.path.join("target");

    // The creation of the ignored directory reaches no queue, so the kept
    // directory produces the burst that adds the later watches.
    tree.dir("target/debug");
    tree.dir("docs");
    let created = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = created.directories();
    assert!(
        directories.contains(&tree.path),
        "the kept directory creation names the workspace root; got {directories:?}"
    );
    assert!(
        !directories
            .iter()
            .any(|directory| directory.starts_with(&target)),
        "the ignored target subtree names no changed directory; got {directories:?}"
    );

    tree.file("target/debug/kvim", "\n");
    tree.file("docs/files.md", "\n");

    let batch = watcher
        .recv()
        .await
        .expect("the coalescing task publishes the burst");
    let directories = batch.directories();
    assert!(
        directories.contains(&tree.path.join("docs")),
        "the kept docs directory carries a watch; got {directories:?}"
    );
    assert!(
        !directories
            .iter()
            .any(|directory| directory.starts_with(&target)),
        "the ignored target subtree carries no watch; got {directories:?}"
    );
    watcher.shutdown().await;
}

#[tokio::test]
async fn a_root_that_does_not_exist_ends_the_published_stream() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("missing-registration");
    let root = tree.root();
    fs::remove_dir_all(&tree.path).expect("the fixture root exists");
    let mut watcher = FileWatcher::start(root, &IGNORED)
        .expect("the start places no watch, so it refuses no readable root");

    let ended = watcher.recv().await;

    assert!(
        ended.is_none(),
        "the refused registration closes the stream, and the consumer then reports the loss"
    );
    watcher.shutdown().await;
}

#[test]
fn the_start_places_no_watch_before_the_task_runs() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("deferred");
    tree.dir("src/tui");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test builds one runtime");
    let guard = runtime.enter();

    let mut watcher =
        FileWatcher::start(tree.root(), &IGNORED).expect("the start accepts an absolute root");

    // The runtime polled no task yet, so the registration cannot have run.
    // A caller therefore reaches its first frame before the first watch.
    assert!(
        matches!(watcher.published.take(), Ok(None)),
        "the start publishes no burst, because it places no watch"
    );
    drop(guard);
    let opening = runtime
        .block_on(watcher.recv())
        .expect("the task opens the stream with one burst");
    assert_eq!(
        opening.fidelity(),
        WatchFidelity::Dropped,
        "the burst reports the window that no watch covered"
    );
    runtime.block_on(watcher.shutdown());
}

#[test]
fn dropping_a_watcher_requests_best_effort_cancellation() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("drop-cancellation");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test builds one runtime");
    let guard = runtime.enter();
    let watcher =
        FileWatcher::start(tree.root(), &IGNORED).expect("the start accepts the root capability");
    let cancellation = watcher.cancellation.clone();

    drop(watcher);

    assert!(cancellation.is_cancelled());
    drop(guard);
    runtime.block_on(async { tokio::task::yield_now().await });
}

#[test]
fn a_complete_walk_reports_no_gap() {
    let tree = TempTree::new("covered");
    tree.dir("src/tui");
    tree.dir("target/debug");
    tree.dir(&chain(20));

    let walk = tree.walk(&BTreeSet::new());

    assert!(
        !walk.truncated,
        "every kept directory of the tree carries one watch"
    );
}

#[test]
fn a_walk_keeps_a_directory_behind_many_entries_of_one_listing() {
    // The removed bound was 4,096 entries of one read. A directory after it
    // had no watch.
    let tree = TempTree::new("wide-directory");
    let wide = tree.dir("wide");
    for index in 0..5000 {
        fs::write(wide.join(index.to_string()), "").expect("the temporary directory is writable");
    }
    for index in 0..10 {
        tree.dir(&format!("wide/d{index}"));
    }

    let walk = tree.walk(&BTreeSet::new());

    assert!(!walk.truncated);
    assert_eq!(
        walk.directories.len(),
        12,
        "the root, `wide`, and 10 below it"
    );
}

#[test]
fn a_directory_that_disappeared_before_the_batch_reports_no_gap() {
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("disappeared");
    let (mut registration, coverage) =
        Registration::start(pending(tree.root())).expect("the platform watches a readable root");
    assert!(coverage.is_complete());

    // The walk found this directory, and another program removed it before
    // the batch. The root still reports that removal.
    let gone = WorktreeDirectoryPath::Relative(
        WorktreeRelativePath::new("gone").expect("the fixture path is valid"),
    );
    let coverage = registration
        .apply(&BTreeSet::new(), std::slice::from_ref(&gone))
        .expect("a refused directory below the root keeps the registration");

    assert!(
        coverage.is_complete(),
        "a directory that no longer exists holds no entry to watch"
    );
    assert!(!registration.directories.contains(&gone));
}

#[test]
fn the_watch_limit_of_the_host_names_its_own_cause() {
    let limit = refusal(&notify::Error::new(ErrorKind::MaxFilesWatch));
    assert_eq!(
        limit,
        WatchCoverage {
            refused: 1,
            at_limit: true,
            truncated: false,
        },
        "the host limit is the one refusal that the user raises"
    );

    let other = refusal(&notify::Error::io(io::Error::from(
        io::ErrorKind::PermissionDenied,
    )));
    assert_eq!(
        other,
        WatchCoverage {
            refused: 1,
            at_limit: false,
            truncated: false,
        },
        "another refusal still leaves the directory without a watch"
    );

    assert!(
        refusal(&notify::Error::path_not_found()).is_complete(),
        "a directory that no longer exists names no gap"
    );
    assert!(
        refusal(&notify::Error::io(io::Error::from(io::ErrorKind::NotFound))).is_complete(),
        "the platform names the same removal as one input failure"
    );
}

#[tokio::test]
async fn the_opening_burst_of_a_complete_registration_reports_no_gap() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("covered-burst");
    tree.dir("src/tui");

    let (watcher, opening) = opened(&tree.path).await;

    assert!(
        opening.coverage().is_complete(),
        "every directory of the workspace carries one watch"
    );
    watcher.shutdown().await;
}

#[tokio::test]
async fn a_shutdown_during_the_registration_ends_the_watch() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("shutdown-early");
    tree.dir("src/tui/render");
    // The start returns before the registration runs, so this shutdown
    // reaches the watcher while that registration is still open.
    let watcher =
        FileWatcher::start(tree.root(), &IGNORED).expect("the start accepts an absolute root");

    watcher.shutdown().await;
}

/// Linux refuses a watch on a directory that the process cannot read. The other
/// platforms accept that watch, so only Linux can prove this rule.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_directory_keeps_the_watches_after_it_in_the_batch() {
    use std::os::unix::fs::PermissionsExt as _;

    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let tree = TempTree::new("refused-in-the-middle");
    let (mut registration, _) =
        Registration::start(pending(tree.root())).expect("the platform watches a readable root");

    let directories: Vec<_> = ["before", "closed-a", "between", "closed-b", "after"]
        .into_iter()
        .map(|name| {
            std::fs::create_dir(tree.root().as_path().join(name)).expect("the fixture exists");
            WorktreeDirectoryPath::Relative(
                WorktreeRelativePath::new(name).expect("the fixture path is valid"),
            )
        })
        .collect();
    let set_mode = |mode| {
        for name in ["closed-a", "closed-b"] {
            std::fs::set_permissions(
                tree.root().as_path().join(name),
                std::fs::Permissions::from_mode(mode),
            )
            .expect("the test owns the fixture");
        }
    };
    set_mode(0o000);
    let coverage = registration.apply(&BTreeSet::new(), &directories);
    set_mode(0o700);

    let coverage = coverage.expect("a refused directory below the root keeps the registration");
    assert_eq!(coverage.refused, 2);
    assert!(
        directories
            .iter()
            .all(|directory| registration.directories.contains(directory))
    );
    let watched = registration
        .watcher
        .watched_paths()
        .expect("the watcher answers");
    for name in ["before", "between", "after"] {
        let path = tree.root().as_path().join(name);
        assert!(watched.iter().any(|watch| watch.path == path), "{name}");
    }
}

#[test]
fn each_event_kind_names_its_path_as_a_changed_file() {
    for kind in [
        WatchKind::Created,
        WatchKind::Removed,
        WatchKind::Renamed,
        WatchKind::RenamedFrom,
        WatchKind::RenamedTo,
        WatchKind::Modified,
        WatchKind::Unknown,
    ] {
        let mut batch = WatchBatch::default();
        batch.push(&event("/work/src/main.rs", kind));
        assert_eq!(batch.files(), [event_directory("src/main.rs")], "{kind:?}");
    }
}

#[test]
fn a_rename_that_names_both_paths_names_the_old_one_first() {
    let both = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
    assert_eq!(classify(both, 0), Some(WatchKind::RenamedFrom));
    assert_eq!(classify(both, 1), Some(WatchKind::RenamedTo));
    let any = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
    assert_eq!(classify(any, 0), Some(WatchKind::Renamed));
}

#[test]
fn a_temporary_file_renamed_over_its_target_names_the_target_alone() {
    let mut batch = WatchBatch::default();
    for (path, kind) in [
        ("/work/src/.main.rs.tmp", WatchKind::Created),
        ("/work/src/.main.rs.tmp", WatchKind::Modified),
        ("/work/src/.main.rs.tmp", WatchKind::RenamedFrom),
        ("/work/src/main.rs", WatchKind::RenamedTo),
    ] {
        batch.push(&event(path, kind));
    }
    assert_eq!(batch.files(), [event_directory("src/main.rs")]);
    assert_eq!(batch.left_files(), [event_directory("src/.main.rs.tmp")]);
    assert!(batch.created_files().is_empty());
    assert_eq!(batch.directories(), [event_directory("src")]);
}

#[test]
fn a_file_created_and_removed_in_one_burst_names_no_change() {
    let mut batch = WatchBatch::default();
    batch.push(&event("/work/src/new.rs", WatchKind::Created));
    batch.push(&event("/work/src/new.rs", WatchKind::Removed));
    batch.push(&event("/work/src/kept.rs", WatchKind::Created));
    batch.push(&event("/work/src/old.rs", WatchKind::Removed));
    assert_eq!(
        batch.files(),
        [
            event_directory("src/kept.rs"),
            event_directory("src/old.rs")
        ],
        "a removed file that the burst did not create still names its change"
    );
    assert_eq!(batch.created_files(), [event_directory("src/kept.rs")]);
    assert_eq!(
        batch.left_files(),
        [event_directory("src/new.rs"), event_directory("src/old.rs")]
    );
}

#[test]
fn a_rename_of_an_unknown_side_leaves_only_a_created_file() {
    // macOS names no side of a rename, and it reports the content change of
    // the temporary file after its rename.
    let mut batch = WatchBatch::default();
    batch.push(&event("/work/src/.main.rs.tmp", WatchKind::Created));
    batch.push(&event("/work/src/.main.rs.tmp", WatchKind::Renamed));
    batch.push(&event("/work/src/.main.rs.tmp", WatchKind::Modified));
    batch.push(&event("/work/src/main.rs", WatchKind::Renamed));
    assert_eq!(batch.files(), [event_directory("src/main.rs")]);
    assert_eq!(batch.left_files(), [event_directory("src/.main.rs.tmp")]);
}

#[test]
fn a_merged_burst_keeps_the_creation_of_the_waiting_one() {
    let mut batch = WatchBatch::default();
    batch.push(&event("/work/src/.main.rs.tmp", WatchKind::Created));
    let mut later = WatchBatch::default();
    later.push(&event("/work/src/.main.rs.tmp", WatchKind::RenamedFrom));
    later.push(&event("/work/src/main.rs", WatchKind::RenamedTo));
    assert_eq!(
        later.files(),
        [
            event_directory("src/.main.rs.tmp"),
            event_directory("src/main.rs")
        ],
        "a burst alone cannot tell a temporary file that an earlier burst created"
    );
    batch.merge(later);
    assert_eq!(batch.files(), [event_directory("src/main.rs")]);
}

#[test]
fn the_file_that_the_watcher_named_last_comes_last() {
    let mut batch = WatchBatch::default();
    batch.push(&event("/work/src/b.rs", WatchKind::Modified));
    batch.push(&event("/work/src/a.rs", WatchKind::Modified));
    batch.push(&event("/work/src/b.rs", WatchKind::Modified));
    assert_eq!(
        batch.files(),
        [event_directory("src/a.rs"), event_directory("src/b.rs")],
        "a path named again moves to the end and appears once"
    );

    let mut later = WatchBatch::default();
    later.push(&event("/work/src/a.rs", WatchKind::Modified));
    later.push(&event("/work/docs/c.md", WatchKind::Created));
    batch.merge(later);
    assert_eq!(
        batch.files(),
        [
            event_directory("src/b.rs"),
            event_directory("src/a.rs"),
            event_directory("docs/c.md"),
        ],
        "a merged burst names its files after the waiting ones"
    );
}

#[test]
fn the_marks_name_each_changed_file_and_no_watched_directory() {
    let tree = TempTree::new("files");
    let root = tree.root();
    let marks = WatchMarks::default();
    marks.set_watched(
        [
            WorktreeDirectoryPath::Root,
            relative("src"),
            relative("src/tui"),
        ]
        .into(),
    );
    let modify = EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Content));
    let create = EventKind::Create(notify::event::CreateKind::File);
    let rename = EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::Both));
    let remove = EventKind::Remove(notify::event::RemoveKind::Folder);

    for result in [
        platform_event(modify, tree.path.join("src/main.rs")),
        platform_event(create, tree.path.join("src/new.rs")),
        Ok(notify::Event::new(rename)
            .add_path(tree.path.join("src/old.rs"))
            .add_path(tree.path.join("docs/moved.rs"))),
        platform_event(remove, tree.path.join("src/tui")),
        platform_event(modify, tree.path.clone()),
        platform_event(modify, tree.path.join("target/debug/out.o")),
        platform_event(create, tree.path.join("src/.git/index")),
    ] {
        mark_notify_result(result, &marks, &root, &IGNORED);
    }
    let change = marks.take();

    assert!(!change.lost);
    assert_eq!(
        change.files.in_order(),
        ["src/main.rs", "src/new.rs", "src/old.rs", "docs/moved.rs"]
            .map(|path| WorktreeRelativePath::new(path).expect("the fixture path is valid")),
        "an ignored path, the root, and a watched directory name no file"
    );
    assert_eq!(
        change.changed,
        [relative("docs"), relative("src")].into(),
        "an ignored path marks no directory either"
    );
}

#[test]
fn a_lost_event_marks_a_burst_that_names_files_as_incomplete() {
    let tree = TempTree::new("files-lost");
    let marks = WatchMarks::default();
    let modify = EventKind::Modify(ModifyKind::Any);
    mark_notify_result(
        platform_event(modify, tree.path.join("main.rs")),
        &marks,
        &tree.root(),
        &IGNORED,
    );
    mark_notify_result(
        Ok(notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)),
        &marks,
        &tree.root(),
        &IGNORED,
    );
    let change = marks.take();
    assert!(change.lost);

    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let batch = registered(&tree).absorb(&change);
    assert_eq!(batch.fidelity(), WatchFidelity::Dropped);
    assert_eq!(batch.files(), [tree.path.join("main.rs")]);
}

#[test]
fn a_created_directory_names_no_changed_file_after_its_watch() {
    let tree = TempTree::new("files-directory");
    let _platform_watcher = PLATFORM_WATCHER.blocking_lock();
    let mut registration = registered(&tree);
    let directory = tree.dir("src");
    let file = tree.file("main.rs", "\n");
    let marks = WatchMarks::default();
    let create = EventKind::Create(notify::event::CreateKind::Any);
    for path in [&directory, &file] {
        mark_notify_result(
            platform_event(create, path.clone()),
            &marks,
            &tree.root(),
            &IGNORED,
        );
    }

    let batch = registration.absorb(&marks.take());

    assert_eq!(batch.directories(), [tree.path.as_path()]);
    assert_eq!(
        batch.files(),
        [file],
        "the new directory carries a watch now"
    );
}

/// Waits for bursts until their files hold every path of `expected`.
async fn files_named(watcher: &mut FileWatcher, expected: &[&Path]) {
    let mut named: BTreeSet<PathBuf> = BTreeSet::new();
    while !expected.iter().all(|path| named.contains(*path)) {
        let batch = watcher
            .recv()
            .await
            .expect("the coalescing task publishes the burst");
        named.extend(batch.files());
    }
}

#[tokio::test]
async fn the_watcher_names_a_changed_a_created_and_a_renamed_file() {
    let _platform_watcher = PLATFORM_WATCHER.lock().await;
    let tree = TempTree::new("files-watch");
    let changed = tree.file("src/main.rs", "one\n");
    let old = tree.file("src/old.rs", "\n");
    let mut watcher = started(&tree.path).await;

    fs::write(&changed, "two\n").expect("the file is writable");
    files_named(&mut watcher, &[&changed]).await;

    let created = tree.file("src/new.rs", "\n");
    files_named(&mut watcher, &[&created]).await;

    let renamed = tree.path.join("src/renamed.rs");
    fs::rename(&old, &renamed).expect("the file is renamable");
    files_named(&mut watcher, &[&old, &renamed]).await;

    tree.file("target/out.rs", "\n");
    fs::write(&changed, "three\n").expect("the file is writable");
    loop {
        let batch = watcher.recv().await.expect("the task publishes the burst");
        let files = batch.files();
        assert!(
            files
                .iter()
                .all(|file| !file.starts_with(tree.path.join("target"))),
            "an ignored path names no file"
        );
        if files.contains(&changed) {
            break;
        }
    }
    watcher.shutdown().await;
}
