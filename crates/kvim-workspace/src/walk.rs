//! The workspace file walk that the file picker uses.
//!
//! The walk reads one directory at a time through
//! [`read_directory`](super::read_directory), so the picker and the file tree
//! share one directory reader. Every step blocks, so the walk runs on the
//! worker service only. A newer walk or `Esc` cancels it (D-023). See
//! `docs/files.md` and `docs/responsiveness.md`.
//!
//! The walk has no directory count and no depth of its own (D-022). It reads
//! each resolved directory once, so a link to a directory repeats no subtree
//! and forms no cycle, and [`WorktreeRelativePath`] refuses a path that the
//! host cannot name.
//!
//! The walk drops the files that the Git ignore rules of the workspace name. It
//! reads the `.gitignore` file of every visited directory and applies the
//! supported pattern subset that `docs/files.md` records. It reads no global
//! ignore file and no Git configuration, because it starts no Git process.

use std::collections::{BTreeSet, VecDeque};
use std::io::Read as _;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use kvim_path::{ResolvedTargetState, WorktreeDirectoryPath, WorktreeRelativePath, WorktreeRoot};

use kvim_settings::FILE_BYTES_MAX;

use super::picker::PICKER_CANDIDATES_MAX;
use super::tree::{EntryKind, Truncation, read_directory};
use crate::open::open_regular;

/// The largest number of files that one walk collects.
///
/// Temporary, D-022: the value follows [`PICKER_CANDIDATES_MAX`] until the
/// picker loads its rows on demand. The list shows its first part and says so.
pub const WALK_FILES_MAX: usize = PICKER_CANDIDATES_MAX;

/// The largest ignore file that the walk reads, in bytes.
///
/// Temporary, D-022: an ignore file is one text, so the value is the bound of
/// one file that the editor loads.
pub const IGNORE_FILE_BYTES_MAX: u64 = FILE_BYTES_MAX;

/// The name of the ignore file that the walk reads.
const IGNORE_FILE_NAME: &str = ".gitignore";

/// The directory that every walk skips, as Git itself does.
const GIT_DIRECTORY: &str = ".git";

/// The separator that the ignore patterns use.
const SEPARATOR: char = '/';

/// The files that one walk found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WalkOutcome {
    /// The validated paths of the files, in directory order.
    pub files: Vec<WorktreeRelativePath>,
    /// Reports whether the list misses a file: the walk reached
    /// [`WALK_FILES_MAX`], was cancelled, or could not read an entry.
    pub truncated: bool,
    /// The ignore files larger than [`IGNORE_FILE_BYTES_MAX`], which the walk
    /// did not apply. The caller names them in a message.
    pub oversized_ignore_files: Vec<WorktreeRelativePath>,
}

/// Collects the files of one workspace, without the ignored files.
///
/// The call blocks. Run it on the worker service only. The walk checks the
/// cancellation token before every directory, so a superseded walk stops as
/// early as one directory read allows.
///
/// The walk stops at [`WALK_FILES_MAX`] files and reports the truncation.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
///
/// use kvim_path::WorktreeRoot;
/// use kvim_workspace::walk_files;
/// use tokio_util::sync::CancellationToken;
///
/// let root = Arc::new(WorktreeRoot::open(std::env::current_dir()?)?);
/// let outcome = walk_files(root, &CancellationToken::new());
/// // A complete walk found every file that the ignore rules keep.
/// assert!(!outcome.truncated || outcome.files.len() <= kvim_workspace::WALK_FILES_MAX);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn walk_files(root: Arc<WorktreeRoot>, cancellation: &CancellationToken) -> WalkOutcome {
    let mut outcome = WalkOutcome::default();
    let mut queue: VecDeque<Directory> = VecDeque::new();
    queue.push_back(Directory {
        path: WorktreeDirectoryPath::Root,
        relative: String::new(),
        rules: None,
    });
    let mut resolved = BTreeSet::new();
    while let Some(directory) = queue.pop_front() {
        if cancellation.is_cancelled() {
            outcome.truncated = true;
            return outcome;
        }
        let Ok(listing) = read_directory(&root, &directory.path) else {
            // An unreadable directory holds no file that the picker can open.
            outcome.truncated = true;
            continue;
        };
        if !resolved.insert(listing.identity.clone()) {
            // A contained link aliases a directory that the walk already read.
            // Keep source order deterministic and never repeat its subtree.
            outcome.truncated = true;
            continue;
        }
        // The shared directory reader skips an entry that it cannot name or
        // inspect, so such a directory also truncates the walk.
        if listing.truncation != Truncation::Complete {
            outcome.truncated = true;
        }
        let rules_read = read_rules(&root, &directory);
        outcome.truncated |= rules_read.truncated;
        outcome.oversized_ignore_files.extend(rules_read.oversized);
        let rules = rules_read.rules;
        for entry in listing.entries {
            if entry.name == GIT_DIRECTORY {
                continue;
            }
            let relative = join(&directory.relative, &entry.name);
            let is_directory = entry.kind == EntryKind::Directory;
            if rules
                .as_deref()
                .is_some_and(|rules| rules.ignores(&relative, is_directory))
            {
                continue;
            }
            let Ok(path) = WorktreeRelativePath::new(Path::new(&relative)) else {
                outcome.truncated = true;
                continue;
            };
            if is_directory {
                queue.push_back(Directory {
                    path: WorktreeDirectoryPath::Relative(path),
                    relative,
                    rules: rules.clone(),
                });
                continue;
            }
            let Ok(resolved) = root.resolve(&path) else {
                // An escaping, dangling, or looping link is not an openable
                // picker candidate. Report the omission through the existing
                // visible truncation state.
                outcome.truncated = true;
                continue;
            };
            if resolved.state() != ResolvedTargetState::Existing
                || root.revalidate(&path, &resolved).is_err()
            {
                outcome.truncated = true;
                continue;
            }
            if outcome.files.len() >= WALK_FILES_MAX {
                outcome.truncated = true;
                return outcome;
            }
            outcome.files.push(path);
        }
    }
    outcome
}

/// One directory that waits for its read.
struct Directory {
    /// The validated directory at or below the root.
    path: WorktreeDirectoryPath,
    /// The path of the directory below the root, with `/` separators.
    relative: String,
    /// The ignore rules that the parent directories established.
    rules: Option<Rc<Rules>>,
}

/// Returns the ignore rules that apply inside one directory.
///
/// The rules of the directory sit above the rules of its parents, so a deeper
/// ignore file decides first.
fn read_rules(root: &WorktreeRoot, directory: &Directory) -> RulesRead {
    let relative = join(&directory.relative, IGNORE_FILE_NAME);
    let Ok(requested) = WorktreeRelativePath::new(Path::new(&relative)) else {
        return RulesRead::truncated(directory);
    };
    let Ok(resolved) = root.resolve(&requested) else {
        return RulesRead::truncated(directory);
    };
    let metadata = match root.directory().metadata(resolved.path().as_path()) {
        Ok(metadata) => metadata,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && resolved.state() == ResolvedTargetState::Missing =>
        {
            return RulesRead::inherited(directory);
        }
        Err(_) => return RulesRead::truncated(directory),
    };
    if !metadata.is_file() {
        return RulesRead::truncated(directory);
    }
    if metadata.len() > IGNORE_FILE_BYTES_MAX {
        return RulesRead::oversized(directory, requested);
    }
    let Ok((file, opened)) = open_regular(
        root.directory(),
        resolved.path().as_path(),
        cap_std::fs::OpenOptions::new().read(true),
    ) else {
        return RulesRead::truncated(directory);
    };
    let opened = metadata_identity(&opened);
    let mut bytes = Vec::new();
    let Ok(_) = file
        .take(IGNORE_FILE_BYTES_MAX.saturating_add(1))
        .read_to_end(&mut bytes)
    else {
        return RulesRead::truncated(directory);
    };
    if bytes.len() > usize::try_from(IGNORE_FILE_BYTES_MAX).unwrap_or(usize::MAX) {
        return RulesRead::oversized(directory, requested);
    }
    let Ok(current) = root.directory().metadata(resolved.path().as_path()) else {
        return RulesRead::truncated(directory);
    };
    if metadata_identity(&current) != opened || root.revalidate(&requested, &resolved).is_err() {
        return RulesRead::truncated(directory);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return RulesRead::truncated(directory);
    };
    // A file holds at most one pattern for each line, so the file bound is
    // the bound of the patterns.
    let patterns: Vec<Pattern> = text.lines().filter_map(Pattern::parse).collect();
    if patterns.is_empty() {
        return RulesRead::inherited(directory);
    }
    RulesRead {
        rules: Some(Rc::new(Rules {
            base: directory.relative.clone(),
            patterns,
            parent: directory.rules.clone(),
        })),
        truncated: false,
        oversized: None,
    }
}

struct RulesRead {
    rules: Option<Rc<Rules>>,
    truncated: bool,
    /// The ignore file that is larger than [`IGNORE_FILE_BYTES_MAX`].
    oversized: Option<WorktreeRelativePath>,
}

impl RulesRead {
    fn inherited(directory: &Directory) -> Self {
        Self {
            rules: directory.rules.clone(),
            truncated: false,
            oversized: None,
        }
    }

    /// The ignore file is too large. The walk lists the files that it would
    /// name, and the caller reports the file.
    fn oversized(directory: &Directory, file: WorktreeRelativePath) -> Self {
        Self {
            rules: directory.rules.clone(),
            truncated: true,
            oversized: Some(file),
        }
    }

    fn truncated(directory: &Directory) -> Self {
        Self {
            rules: directory.rules.clone(),
            truncated: true,
            oversized: None,
        }
    }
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

/// Returns the path of one entry inside one directory.
fn join(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        return name.to_owned();
    }
    format!("{directory}{SEPARATOR}{name}")
}

/// The ignore patterns of one directory and of every directory above it.
struct Rules {
    /// The directory that owns the patterns, relative to the workspace root.
    base: String,
    /// The patterns of that directory, in file order.
    patterns: Vec<Pattern>,
    /// The rules of the directories above.
    parent: Option<Rc<Rules>>,
}

impl Rules {
    /// Reports whether the rules drop one entry.
    ///
    /// The innermost ignore file decides first, and the last matching pattern
    /// of one file wins. Both rules follow Git.
    fn ignores(&self, relative: &str, is_directory: bool) -> bool {
        let mut node = Some(self);
        while let Some(rules) = node {
            if let Some(local) = strip_base(&rules.base, relative) {
                let components: Vec<&str> = local.split(SEPARATOR).collect();
                for pattern in rules.patterns.iter().rev() {
                    if pattern.matches(&components, is_directory) {
                        return !pattern.negated;
                    }
                }
            }
            node = rules.parent.as_deref();
        }
        false
    }
}

/// Returns the path of one entry below the directory that owns one rule.
fn strip_base<'a>(base: &str, relative: &'a str) -> Option<&'a str> {
    if base.is_empty() {
        return Some(relative);
    }
    relative
        .strip_prefix(base)
        .and_then(|rest| rest.strip_prefix(SEPARATOR))
}

/// One supported Git ignore pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Pattern {
    /// The path components of the glob, without the markers of the pattern.
    glob: Vec<String>,
    /// Reports whether the pattern keeps a file that an earlier pattern drops.
    negated: bool,
    /// Reports whether the pattern names directories alone.
    directory_only: bool,
    /// Reports whether the pattern starts at the directory of its ignore file.
    anchored: bool,
}

impl Pattern {
    /// Parses one line of one ignore file.
    ///
    /// A comment, an empty line, and a line that holds only spaces name no
    /// pattern.
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (negated, rest) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let (directory_only, rest) = match rest.strip_suffix(SEPARATOR) {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let (rooted, rest) = match rest.strip_prefix(SEPARATOR) {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        if rest.is_empty() {
            return None;
        }
        Some(Self {
            glob: rest.split(SEPARATOR).map(str::to_owned).collect(),
            negated,
            directory_only,
            // A pattern that holds a separator starts at the directory of its
            // ignore file. Every other pattern names one entry at any depth.
            anchored: rooted || rest.contains(SEPARATOR),
        })
    }

    /// Reports whether the pattern names the entry at one path.
    ///
    /// `relative` holds the path components of the entry below the directory
    /// of the ignore file.
    fn matches(&self, relative: &[&str], is_directory: bool) -> bool {
        if self.directory_only && !is_directory {
            return false;
        }
        if self.anchored {
            return glob_matches(&self.glob, relative);
        }
        match (self.glob.as_slice(), relative.last()) {
            ([glob], Some(name)) => component_matches(glob, name),
            _ => false,
        }
    }
}

/// The glob component that names any number of directories.
const ANY_DIRECTORIES: &str = "**";

/// Reports whether one glob names one path, both as path components.
///
/// The rule follows Git. A component `**` names any number of directories, and
/// none too. As the last component it names each entry inside the directory
/// before it, so it needs one component at least. Every other component names
/// exactly one path component (see [`component_matches`]).
fn glob_matches(glob: &[String], path: &[&str]) -> bool {
    let mut glob_index = 0_usize;
    let mut path_index = 0_usize;
    // The position where the scan restarts after a longer match fails: the
    // glob component after the newest `**`, and the path component that this
    // `**` takes next. An older `**` needs no restart, because the newest one
    // can take every component that the older one would.
    let mut restart: Option<(usize, usize)> = None;
    while path_index < path.len() {
        match glob.get(glob_index).map(String::as_str) {
            Some(ANY_DIRECTORIES) => {
                glob_index = glob_index.saturating_add(1);
                if glob_index == glob.len() {
                    // The last `**` names everything inside, which is there.
                    return true;
                }
                restart = Some((glob_index, path_index));
                continue;
            }
            Some(component) if component_matches(component, path[path_index]) => {
                glob_index = glob_index.saturating_add(1);
                path_index = path_index.saturating_add(1);
                continue;
            }
            Some(_) | None => {}
        }
        let Some((after, taken)) = restart else {
            return false;
        };
        path_index = taken.saturating_add(1);
        glob_index = after;
        restart = Some((after, path_index));
    }
    // A `**` that is left needs one component more, so it does not match.
    glob_index == glob.len()
}

/// Reports whether one glob component names one path component.
///
/// `?` names one character and `*` names any characters. Neither sees a path
/// separator, because a component holds none. Two stars inside a component act
/// as one, as in Git. Every other character matches itself.
fn component_matches(glob: &str, name: &str) -> bool {
    let glob: Vec<char> = glob.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let mut glob_index = 0_usize;
    let mut name_index = 0_usize;
    // The glob position after the newest star, and the character that this
    // star takes next.
    let mut restart: Option<(usize, usize)> = None;
    while name_index < name.len() {
        match glob.get(glob_index) {
            Some('*') => {
                glob_index = glob_index.saturating_add(1);
                restart = Some((glob_index, name_index));
                continue;
            }
            Some(expected) if *expected == '?' || *expected == name[name_index] => {
                glob_index = glob_index.saturating_add(1);
                name_index = name_index.saturating_add(1);
                continue;
            }
            Some(_) | None => {}
        }
        let Some((after, taken)) = restart else {
            return false;
        };
        name_index = taken.saturating_add(1);
        glob_index = after;
        restart = Some((after, name_index));
    }
    glob.iter().skip(glob_index).all(|value| *value == '*')
}

#[cfg(test)]
#[path = "walk_tests.rs"]
mod tests;
