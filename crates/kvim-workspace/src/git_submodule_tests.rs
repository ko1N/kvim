use std::fs;
use std::sync::Arc;

use kvim_path::WorktreeRoot;
use kvim_runtime::{
    ProcessOutput, ProcessRequest, PublicationGate, RequestSlot, Runtime, RuntimeLimits,
};

use super::*;
use crate::diff::{
    BaseRevision, DiffComparison, DiffContent, DiffRevision, DiffTarget, WorktreeDiff,
};
use crate::diff_capture::{WorktreeDiffRead, WorktreeDiffRequest};
use crate::git::{GitStatus, GitStatusRead, GitStatusRequest, GitStatusSnapshot};
use crate::temp::{TempDir, TempRepository, isolate_from_host};

/// Runs one bounded command through the process service of the editor.
async fn run(mut command: ProcessRequest) -> ProcessOutput {
    isolate_from_host(&mut command);
    let limits = RuntimeLimits::new(1, 1, 1).expect("every capacity is nonzero");
    let (runtime, mut events) = Runtime::<ProcessOutput>::with_limits(limits);
    let handle =
        PublicationGate::default().begin(RequestSlot::new(1), &runtime.cancellation_root());
    runtime
        .submit_process(handle, command, |output| output)
        .expect("the isolated runtime holds one free permit");
    let event = events
        .recv()
        .await
        .expect("every request produces a result");
    let output = event.result.expect("the test host provides git");
    runtime.shutdown().await;
    output
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("the test host starts one Tokio runtime")
        .block_on(future)
}

fn open(repository: &TempRepository) -> Arc<WorktreeRoot> {
    Arc::new(WorktreeRoot::open(repository.path()).expect("the fixture root is one directory"))
}

/// Reads the status and counts the commands.
fn status(repository: &TempRepository) -> (GitStatusSnapshot, usize) {
    let mut request = GitStatusRequest::new(open(repository));
    block_on(async move {
        let mut commands = 0;
        loop {
            commands += 1;
            let output = run(request.command()).await;
            match request.publish(&output).expect("the repository reads") {
                GitStatusRead::Pending(next) => request = next,
                GitStatusRead::Published(snapshot) => return (snapshot, commands),
            }
        }
    })
}

fn capture(repository: &TempRepository, comparison: DiffComparison) -> WorktreeDiff {
    let mut request = WorktreeDiffRequest::new(open(repository), comparison, DiffTarget::Worktree);
    block_on(async move {
        loop {
            let output = run(request.command()).await;
            match request.publish(&output).expect("the repository captures") {
                WorktreeDiffRead::Pending(next) => request = *next,
                WorktreeDiffRead::Published(diff) => return *diff,
            }
        }
    })
}

fn relative(path: &str) -> WorktreeRelativePath {
    WorktreeRelativePath::new(path).expect("the fixture path is contained")
}

/// What one review row shows for a submodule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Absent,
    Listed,
    NotChecked,
}

fn row(diff: &WorktreeDiff, name: &str) -> Row {
    match diff.file(&relative(name)).map(|file| file.content()) {
        None => Row::Absent,
        Some(DiffContent::NotChecked) => Row::NotChecked,
        Some(_) => Row::Listed,
    }
}

/// A library that holds one file, one filtered file, and its own submodule.
fn library() -> (TempRepository, TempRepository) {
    let leaf = TempRepository::new("submodule-leaf");
    let middle = TempRepository::new("submodule-middle");
    for repository in [&leaf, &middle] {
        repository.file("inner.txt", "one\n");
        repository.file("table.dat", "one\n");
        repository.file(".gitattributes", "*.dat filter=demo\n");
        repository.commit("record the files");
    }
    middle.add_submodule(&leaf, "deep");
    middle.commit("add the leaf");
    (leaf, middle)
}

/// Turns the filter of the fixture on in one submodule.
fn filter(repository: &TempRepository, name: &str) {
    repository.git(&["-C", name, "config", "filter.demo.clean", "false"]);
}

#[test]
fn each_submodule_reports_what_its_own_read_proves() {
    let (_leaf, library) = library();
    let repository = TempRepository::new("submodule-states");
    let outside = TempDir::new("submodule-outside");
    let cases: [(&str, Option<GitStatus>, Row); 18] = [
        ("clean", None, Row::Absent),
        ("tracked", Some(GitStatus::Modified), Row::Listed),
        ("staged", Some(GitStatus::Modified), Row::Listed),
        ("removed", Some(GitStatus::Modified), Row::Listed),
        ("untracked", Some(GitStatus::Modified), Row::Listed),
        ("ignored", None, Row::Absent),
        ("deep-tracked", Some(GitStatus::Modified), Row::Listed),
        ("deep-untracked", Some(GitStatus::Modified), Row::Listed),
        ("filtered-quiet", Some(GitStatus::NotChecked), Row::Absent),
        ("filtered", Some(GitStatus::NotChecked), Row::NotChecked),
        (
            "filtered-and-changed",
            Some(GitStatus::Modified),
            Row::Listed,
        ),
        (
            "deep-filtered",
            Some(GitStatus::NotChecked),
            Row::NotChecked,
        ),
        ("pointer", Some(GitStatus::StagedAndModified), Row::Listed),
        ("unpopulated", None, Row::Absent),
        (
            "no-repository",
            Some(GitStatus::NotChecked),
            Row::NotChecked,
        ),
        (
            "broken-gitfile",
            Some(GitStatus::NotChecked),
            Row::NotChecked,
        ),
        ("elsewhere", Some(GitStatus::NotChecked), Row::NotChecked),
        // The outer read reports the change of the entry kind itself.
        ("linked", Some(GitStatus::Modified), Row::Listed),
    ];
    for (name, ..) in cases {
        repository.add_submodule(&library, name);
    }
    repository.commit("add the submodules");
    let base = BaseRevision::new(&repository.head()).expect("git writes one identifier");

    repository.file("tracked/inner.txt", "two\n");
    repository.file("staged/inner.txt", "two\n");
    repository.git(&["-C", "staged", "add", "inner.txt"]);
    fs::remove_file(repository.join("removed/inner.txt")).expect("the file exists");
    repository.file("untracked/new.txt", "new\n");
    repository.file(".git/modules/ignored/info/exclude", "*.log\n");
    repository.file("ignored/build.log", "new\n");
    repository.file("deep-tracked/deep/inner.txt", "two\n");
    repository.file("deep-untracked/deep/new.txt", "new\n");
    filter(&repository, "filtered-quiet");
    for name in ["filtered", "filtered-and-changed"] {
        filter(&repository, name);
        repository.file(&format!("{name}/table.dat"), "two\n");
    }
    repository.file("filtered-and-changed/inner.txt", "two\n");
    filter(&repository, "deep-filtered/deep");
    repository.file("deep-filtered/deep/table.dat", "two\n");
    repository.git(&[
        "-C",
        "pointer",
        "commit",
        "--allow-empty",
        "--message",
        "move",
    ]);
    repository.git(&["add", "pointer"]);
    repository.file("pointer/inner.txt", "two\n");
    repository.git(&["submodule", "deinit", "--force", "unpopulated"]);
    // Git then finds the repository above, whose files must not count.
    fs::remove_file(repository.join("no-repository/.git")).expect("the file exists");
    fs::create_dir(repository.join("no-repository/.git")).expect("the directory is new");
    repository.file("broken-gitfile/.git", "gitdir: /nonexistent\n");
    repository.git(&[
        "-C",
        "elsewhere",
        "config",
        "core.worktree",
        outside.path.to_str().expect("the fixture path is text"),
    ]);
    fs::rename(repository.join("linked"), outside.join("linked")).expect("the move stays local");
    std::os::unix::fs::symlink(outside.join("linked"), repository.join("linked"))
        .expect("the link is new");

    let (snapshot, _) = status(&repository);
    let since_base = capture(&repository, DiffComparison::CommitToWorktree(base));
    let unstaged = capture(&repository, DiffComparison::IndexToWorktree);

    for (name, expected, reviewed) in cases {
        assert_eq!(snapshot.state(&relative(name)), expected, "{name}");
        assert_eq!(row(&since_base, name), reviewed, "since base: {name}");
        assert_eq!(row(&unstaged, name), reviewed, "unstaged: {name}");
    }
}

#[test]
fn a_later_worktree_setting_cannot_move_the_read() {
    let (_leaf, library) = library();
    let repository = TempRepository::new("submodule-moved-worktree");
    repository.add_submodule(&library, "vendor");
    repository.commit("add the submodule");
    let outside = TempDir::new("submodule-other-worktree");
    outside.file("secret.txt", "outside\n");

    let mut request = GitStatusRequest::new(open(&repository));
    let snapshot = block_on(async move {
        loop {
            let command = request.command();
            // The setting arrives after the check of the worktree top.
            if command.args.iter().any(|argument| argument == "ls-files") && command.args[0] == "-C"
            {
                repository.git(&[
                    "-C",
                    "vendor",
                    "config",
                    "core.worktree",
                    outside.path.to_str().expect("the fixture path is text"),
                ]);
            }
            let output = run(command).await;
            match request.publish(&output).expect("the repository reads") {
                GitStatusRead::Pending(next) => request = next,
                GitStatusRead::Published(snapshot) => return snapshot,
            }
        }
    });

    // Another worktree holds none of the files, so it would read as changed.
    assert_eq!(snapshot.state(&relative("vendor")), None);
}

#[test]
fn only_a_populated_submodule_adds_commands() {
    let (_leaf, library) = library();
    let repository = TempRepository::new("submodule-commands");
    repository.file("source.txt", "one\n");
    repository.commit("base");
    // The prefix, the drivers, the tracked entries, and the records.
    assert_eq!(status(&repository).1, 4);

    repository.add_submodule(&library, "vendor");
    repository.commit("add the submodule");
    repository.git(&["submodule", "deinit", "--force", "vendor"]);
    assert_eq!(status(&repository).1, 4);
}

#[test]
fn the_identity_of_a_candidate_follows_the_state_of_a_submodule() {
    let (_leaf, library) = library();
    let repository = TempRepository::new("submodule-identity");
    repository.add_submodule(&library, "vendor");
    repository.commit("add the submodule");
    let base = BaseRevision::new(&repository.head()).expect("git writes one identifier");
    let revision = || -> DiffRevision {
        capture(&repository, DiffComparison::CommitToWorktree(base)).revision()
    };

    let clean = revision();
    repository.file("vendor/deep/inner.txt", "two\n");
    let nested = revision();
    repository.file("vendor/new.txt", "new\n");
    let more = revision();
    // The row of a moved commit exists with and without a further change.
    repository.git(&[
        "-C",
        "vendor",
        "commit",
        "--allow-empty",
        "--message",
        "move",
    ]);
    let moved_dirty = revision();
    fs::remove_file(repository.join("vendor/new.txt")).expect("the file exists");
    repository.file("vendor/deep/inner.txt", "one\n");
    let moved = revision();
    repository.git(&[
        "-C",
        "vendor",
        "commit",
        "--allow-empty",
        "--message",
        "again",
    ]);
    let moved_again = revision();

    let distinct = [clean, nested, more, moved_dirty, moved, moved_again];
    for (position, identity) in distinct.iter().enumerate() {
        assert!(
            !distinct[..position].contains(identity),
            "state {position} shares an identity"
        );
    }
}

#[test]
fn a_submodule_command_without_output_leaves_only_that_submodule_unchecked() {
    let (_leaf, library) = library();
    let repository = TempRepository::new("submodule-bound");
    repository.file("source.txt", "one\n");
    repository.commit("base");
    repository.add_submodule(&library, "vendor");
    repository.commit("add the submodule");
    repository.file("source.txt", "two\n");

    let mut request = GitStatusRequest::new(open(&repository));
    let snapshot = block_on(async move {
        loop {
            // The process service reports a passed bound without an output.
            let step = match request.after_failure() {
                Some(step) => step,
                None => {
                    let output = run(request.command()).await;
                    request.publish(&output).expect("the repository reads")
                }
            };
            match step {
                GitStatusRead::Pending(next) => request = next,
                GitStatusRead::Published(snapshot) => return snapshot,
            }
        }
    });

    for (name, expected) in [
        ("source.txt", GitStatus::Modified),
        ("vendor", GitStatus::NotChecked),
    ] {
        assert_eq!(snapshot.state(&relative(name)), Some(expected), "{name}");
    }
}

#[test]
fn a_status_answer_proves_a_change_only_without_a_filter() {
    let filtered = BTreeSet::from([PathBuf::from("a table.dat")]);
    let tracked = |state: &str, path: &str| format!("1 {state} N... 1 1 1 a b {path}\0");
    let renamed = "2 R. N... 1 1 1 a b R100 new.rs\0? old.rs\0";
    let cases = [
        (String::new(), SubmoduleState::Filtered),
        (tracked(".M", "a table.dat"), SubmoduleState::Unconfirmed),
        (tracked("M.", "a table.dat"), SubmoduleState::Changed),
        (tracked(".D", "a table.dat"), SubmoduleState::Changed),
        (tracked(".M", "table.dat"), SubmoduleState::Changed),
        (renamed.to_owned(), SubmoduleState::Changed),
        ("? new.txt\0".to_owned(), SubmoduleState::Changed),
        (
            "u UU N... 1 1 1 1 a b c a\0".to_owned(),
            SubmoduleState::Changed,
        ),
        (
            tracked(".M", "a table.dat") + "? new.txt\0",
            SubmoduleState::Changed,
        ),
    ];
    for (answer, expected) in cases {
        assert_eq!(
            status_state(answer.as_bytes(), &filtered),
            expected,
            "{answer:?}"
        );
    }
    assert_eq!(status_state(b"", &BTreeSet::new()), SubmoduleState::Clean);
}
