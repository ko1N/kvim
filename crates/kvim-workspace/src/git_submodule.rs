//! The guarded read of each submodule of one repository (D-025).
//!
//! A submodule has its own configuration, so Git never enters one. This walk
//! reads each populated submodule with the same protection as the repository
//! itself: its own configuration listing, its own filter overrides, and the
//! same execution policy. It reads nested submodules in the same way. The status
//! read and the diff capture share it. See `docs/git.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use blake3::Hasher;
use kvim_path::{ResolvedTargetState, WorktreeDirectoryPath, WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{PROCESS_INPUT_BYTES_MAX, PROCESS_OUTPUT_BYTES_MAX, ProcessRequest};

use crate::diff::{DIGEST_BYTES, absorb};
use crate::git::{GIT_PREFIX_OUTPUT_BYTES_MAX, GitExecutionPolicy, TrackedEntries};
use crate::git_filter::{ATTRIBUTE_ARGUMENTS, FilterDrivers, write_paths};

/// The arguments that name the top of the worktree that Git would read.
const PLACE_ARGUMENTS: [&str; 2] = ["rev-parse", "--show-toplevel"];

/// The arguments that list every tracked entry of one submodule.
const TRACKED_ARGUMENTS: [&str; 5] = ["ls-files", "--stage", "-z", "--", "."];

/// The arguments of the status read of one submodule.
///
/// The untracked mode is explicit, so no configuration of the submodule hides
/// an untracked file. Git enters no nested submodule, which gets its own read.
const STATUS_ARGUMENTS: [&str; 8] = [
    "status",
    "--porcelain=v2",
    "-z",
    "--ignored=no",
    "--untracked-files=normal",
    "--ignore-submodules=dirty",
    "--",
    ".",
];

/// The entry that a populated submodule holds.
const GIT_ENTRY: &str = ".git";

/// The fields of one ordinary record after its two-character type.
const ORDINARY_FIELDS: usize = 8;

/// The fields of one renamed record after its two-character type.
const RENAMED_FIELDS: usize = 9;

/// What the guarded read knows about the working tree of one submodule.
///
/// The variants rise, so the state of a submodule that holds nested ones is the
/// greatest state of all of them.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum SubmoduleState {
    /// Nothing differs from the commit of the submodule.
    Clean,
    /// A file uses a filter, and Git reports no change without that filter.
    Filtered,
    /// Kvim cannot tell: Git reports a change of a filtered file only, or a read
    /// failed, or the submodule is not where its entry names it.
    Unconfirmed,
    /// The submodule holds a change that needs no filter to prove.
    Changed,
}

/// The result of the walk for one submodule of the repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SubmoduleReading {
    pub(crate) state: SubmoduleState,
    /// Covers every path and every status record that the read saw.
    pub(crate) digest: [u8; DIGEST_BYTES],
}

/// The readings of every populated submodule, by the path below the root.
pub(crate) type SubmoduleReadings = BTreeMap<PathBuf, SubmoduleReading>;

/// The next step of one walk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SubmoduleStep {
    /// The walk needs one further command.
    Running(Box<SubmoduleWalk>),
    /// Every submodule has a reading.
    Finished(SubmoduleReadings),
}

/// The command that the read of one repository runs next.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Stage {
    /// Prove that Git reads the directory of the submodule.
    Place,
    /// List the filter drivers.
    Drivers,
    /// List the tracked entries.
    Tracked(FilterDrivers),
    /// Name the filter attribute of each tracked regular file.
    Attributes(FilterDrivers, TrackedEntries),
    /// Read the status records.
    Status(FilterDrivers, BTreeSet<PathBuf>),
}

/// The walk over the submodules of one repository, one command at a time.
///
/// It reads one submodule of the repository and all submodules below it before
/// the next one. Each nested path is longer than the path above it, so the path
/// bounds of [`WorktreeRelativePath`] bound the depth. Git names a worktree top
/// without symbolic links, so the check of the first command also stops at a
/// link, and no cycle exists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SubmoduleWalk {
    /// The submodules of the repository that wait for their read.
    waiting: Vec<WorktreeRelativePath>,
    /// The submodule of the repository that the walk reads now.
    top: WorktreeRelativePath,
    /// The reading of `top`, which every repository below it extends.
    reading: SubmoduleReading,
    /// The nested submodules of `top` that wait for their read.
    nested: Vec<WorktreeRelativePath>,
    /// The repository that the next command reads.
    current: WorktreeRelativePath,
    stage: Stage,
    finished: SubmoduleReadings,
}

/// Whether the directory of one submodule holds a repository to read.
enum Population {
    /// No working tree exists, so the answer of the outer read is complete.
    Empty,
    /// A working tree exists at exactly this path.
    Populated,
    /// The lookup failed, or a symbolic link leaves the root.
    Unreadable,
}

fn population(root: &WorktreeRoot, path: &WorktreeRelativePath) -> Population {
    let requested = WorktreeDirectoryPath::Relative(path.clone());
    let Ok(resolved) = root.resolve_directory(&requested) else {
        return Population::Unreadable;
    };
    if resolved.state() == ResolvedTargetState::Missing {
        return Population::Empty;
    }
    match root
        .directory()
        .symlink_metadata(path.as_path().join(GIT_ENTRY))
    {
        Ok(_) => Population::Populated,
        // The entry is missing, or `path` names a file instead of a directory.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Population::Empty
        }
        Err(_) => Population::Unreadable,
    }
}

/// The reading of a submodule before any command ran.
const UNREAD: SubmoduleReading = SubmoduleReading {
    state: SubmoduleState::Clean,
    digest: [0; DIGEST_BYTES],
};

impl SubmoduleReading {
    fn record(&mut self, state: SubmoduleState, path: &WorktreeRelativePath, evidence: &[u8]) {
        self.state = self.state.max(state);
        let mut hasher = Hasher::new();
        hasher.update(&self.digest);
        absorb(&mut hasher, path.as_path().as_os_str().as_bytes());
        hasher.update(&[state as u8]);
        absorb(&mut hasher, evidence);
        self.digest = *hasher.finalize().as_bytes();
    }
}

impl SubmoduleWalk {
    /// Starts the walk over the submodules of one repository.
    ///
    /// A repository without a populated submodule finishes at once and runs no
    /// command.
    pub(crate) fn start(
        root: &WorktreeRoot,
        submodules: BTreeSet<WorktreeRelativePath>,
    ) -> SubmoduleStep {
        Self::next_top(root, submodules.into_iter().collect(), BTreeMap::new())
    }

    fn next_top(
        root: &WorktreeRoot,
        mut waiting: Vec<WorktreeRelativePath>,
        mut finished: SubmoduleReadings,
    ) -> SubmoduleStep {
        while let Some(top) = waiting.pop() {
            match population(root, &top) {
                Population::Empty => {}
                Population::Unreadable => {
                    let mut reading = UNREAD;
                    reading.record(SubmoduleState::Unconfirmed, &top, &[]);
                    finished.insert(top.as_path().to_path_buf(), reading);
                }
                Population::Populated => {
                    return SubmoduleStep::Running(Box::new(Self {
                        waiting,
                        current: top.clone(),
                        top,
                        reading: UNREAD,
                        nested: Vec::new(),
                        stage: Stage::Place,
                        finished,
                    }));
                }
            }
        }
        SubmoduleStep::Finished(finished)
    }

    /// Returns the command of the current stage.
    ///
    /// Git changes to the submodule itself, so a directory that disappears is a
    /// refusal of Git and no failure to start it. Every command after the first
    /// names the working tree, so no setting of the submodule can move the read
    /// out of its directory. The caller sets the deadline.
    pub(crate) fn command(&self, policy: &GitExecutionPolicy) -> ProcessRequest {
        let (mut request, output_bytes_max) = match &self.stage {
            Stage::Place => (
                policy.command(&PLACE_ARGUMENTS),
                GIT_PREFIX_OUTPUT_BYTES_MAX,
            ),
            Stage::Drivers => (policy.filter_listing(), PROCESS_OUTPUT_BYTES_MAX),
            Stage::Tracked(drivers) => (
                policy.command_without_filters(&TRACKED_ARGUMENTS, drivers),
                PROCESS_OUTPUT_BYTES_MAX,
            ),
            Stage::Attributes(drivers, tracked) => {
                let mut request = policy.command_without_filters(&ATTRIBUTE_ARGUMENTS, drivers);
                write_paths(&mut request, tracked.files.iter().map(Vec::as_slice));
                (request, PROCESS_OUTPUT_BYTES_MAX)
            }
            Stage::Status(drivers, _) => (
                policy.command_without_filters(&STATUS_ARGUMENTS, drivers),
                PROCESS_OUTPUT_BYTES_MAX,
            ),
        };
        let mut arguments = vec![
            OsString::from("-C"),
            self.current.as_path().as_os_str().to_os_string(),
        ];
        // The first command must see the working tree that the configuration of
        // the submodule names, because it decides whether that is this one.
        if self.stage != Stage::Place {
            arguments.push(OsString::from("--work-tree=."));
        }
        arguments.append(&mut request.args);
        request.args = arguments;
        request.output_bytes_max = output_bytes_max;
        request
    }

    /// Takes the answer of the current command, or `None` for a failed read.
    pub(crate) fn publish(mut self, root: &WorktreeRoot, answer: Option<&[u8]>) -> SubmoduleStep {
        let Some(stdout) = answer else {
            return self.leave(root, SubmoduleState::Unconfirmed, &[]);
        };
        self.stage = match std::mem::replace(&mut self.stage, Stage::Place) {
            Stage::Place => {
                // An invalid `.git` directory makes Git read the repository
                // above, `core.worktree` can name any other directory, and a
                // symbolic link stands for one too.
                let top = stdout.strip_suffix(b"\n").unwrap_or(stdout);
                let expected = root.as_path().join(self.current.as_path());
                if OsStr::from_bytes(top) != expected.as_os_str() {
                    return self.leave(root, SubmoduleState::Unconfirmed, &[]);
                }
                Stage::Drivers
            }
            Stage::Drivers => Stage::Tracked(FilterDrivers::parse(stdout)),
            Stage::Tracked(drivers) => {
                let tracked = TrackedEntries::parse(stdout);
                self.queue_nested(root, &tracked.submodules);
                let input_bytes: usize = tracked.files.iter().map(|path| path.len() + 1).sum();
                if !drivers.any_converts() || tracked.files.is_empty() {
                    Stage::Status(drivers, BTreeSet::new())
                } else if input_bytes <= PROCESS_INPUT_BYTES_MAX {
                    Stage::Attributes(drivers, tracked)
                } else {
                    return self.leave(root, SubmoduleState::Unconfirmed, &[]);
                }
            }
            Stage::Attributes(drivers, _) => {
                let filtered = drivers
                    .filtered(stdout)
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
                Stage::Status(drivers, filtered)
            }
            Stage::Status(_, filtered) => {
                let state = status_state(stdout, &filtered);
                return self.leave(root, state, stdout);
            }
        };
        SubmoduleStep::Running(Box::new(self))
    }

    /// Queues the populated submodules of the current repository.
    fn queue_nested(&mut self, root: &WorktreeRoot, submodules: &BTreeSet<WorktreeRelativePath>) {
        for relative in submodules {
            let joined = self.current.as_path().join(relative.as_path());
            let Ok(path) = WorktreeRelativePath::new(joined) else {
                self.reading
                    .record(SubmoduleState::Unconfirmed, &self.current, &[]);
                continue;
            };
            match population(root, &path) {
                Population::Empty => {}
                Population::Unreadable => {
                    self.reading.record(SubmoduleState::Unconfirmed, &path, &[]);
                }
                Population::Populated => self.nested.push(path),
            }
        }
    }

    /// Records the current repository and moves to the next one.
    fn leave(
        mut self,
        root: &WorktreeRoot,
        state: SubmoduleState,
        evidence: &[u8],
    ) -> SubmoduleStep {
        self.reading.record(state, &self.current, evidence);
        if let Some(next) = self.nested.pop() {
            self.current = next;
            self.stage = Stage::Place;
            return SubmoduleStep::Running(Box::new(self));
        }
        self.finished
            .insert(self.top.as_path().to_path_buf(), self.reading);
        Self::next_top(root, self.waiting, self.finished)
    }
}

/// Returns the state that the status records of one repository prove.
///
/// The records match the ones that make plain `git status` report a submodule
/// as modified: a tracked change, a staged change, a conflict, and an untracked
/// file. The worktree half of a filtered file proves nothing, because Git
/// compared it without the filter.
fn status_state(stdout: &[u8], filtered: &BTreeSet<PathBuf>) -> SubmoduleState {
    let mut state = if filtered.is_empty() {
        SubmoduleState::Clean
    } else {
        SubmoduleState::Filtered
    };
    let mut records = stdout.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        let fields = match record.first() {
            Some(b'1') => ORDINARY_FIELDS,
            Some(b'2') => {
                // The original path of a rename is one further record.
                records.next();
                RENAMED_FIELDS
            }
            Some(b'u' | b'?') => return SubmoduleState::Changed,
            _ => continue,
        };
        // The record is `<type> <XY> ...`, and the path is its last field.
        let (Some(&staged), Some(&worktree)) = (record.get(2), record.get(3)) else {
            continue;
        };
        let path = record.splitn(fields + 1, |byte| *byte == b' ').last();
        let unproven = staged == b'.'
            && worktree != b'D'
            && path.is_some_and(|path| filtered.contains(Path::new(OsStr::from_bytes(path))));
        if !unproven {
            return SubmoduleState::Changed;
        }
        state = SubmoduleState::Unconfirmed;
    }
    state
}

#[cfg(test)]
#[path = "git_submodule_tests.rs"]
mod tests;
