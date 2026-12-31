//! The committed text of one path, read at the commit that `HEAD` names.
//!
//! The commit marks of a buffer compare its text with the text of its file at
//! `HEAD`. [`CommittedTextRequest::command`] builds one `git cat-file --batch`
//! read under [`GitExecutionPolicy`]. The read names the object by the commit
//! that the status read reported, so the text and the commit always agree. The
//! read starts no filter, because `cat-file` converts no content without
//! `--filters` (D-013). See `docs/changes.md`.

use std::os::unix::ffi::OsStrExt as _;
use std::str;
use std::sync::Arc;

use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{OutputBound, ProcessOutput, ProcessRequest};

use crate::git::{GitExecutionPolicy, GitUnavailable};

/// The arguments of the read of one object.
const BATCH_ARGUMENTS: [&str; 2] = ["cat-file", "--batch"];

/// The prefix of the status header that names the commit of `HEAD`.
const HEAD_HEADER: &[u8] = b"# branch.oid ";

/// The value of that header in a repository without a commit.
const UNBORN: &[u8] = b"(initial)";

/// The longest object name that Git writes: SHA-256 in hexadecimal.
const OBJECT_NAME_BYTES_MAX: usize = 64;

/// The shortest object name that Git writes: SHA-1 in hexadecimal.
const OBJECT_NAME_BYTES_MIN: usize = 40;

/// The longest header line of one object: the name, the type, and the size.
///
/// Anchor: the name above, the longest type `commit`, the 20 digits of a
/// 64-bit size, two blanks, and the line ending.
const OBJECT_HEADER_BYTES_MAX: usize = OBJECT_NAME_BYTES_MAX + 6 + 20 + 3;

/// The answer of `cat-file --batch` for a name that resolves to no object.
const MISSING_SUFFIX: &[u8] = b" missing";

/// The commit that `HEAD` names in one status read.
///
/// # Examples
///
/// ```
/// use kvim_workspace::GitHead;
///
/// assert_eq!(GitHead::parse_header(b"# branch.oid (initial)"), Some(GitHead::Unborn));
/// assert!(GitHead::parse_header(b"# branch.head main").is_none());
/// ```
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum GitHead {
    /// The repository holds no commit yet, so every file is new.
    Unborn,
    /// The object name of the commit, in hexadecimal.
    Commit(String),
}

impl GitHead {
    /// Parses the `# branch.oid` header of `git status --porcelain=v2 --branch`.
    ///
    /// Returns `None` for every other record and for a malformed name.
    #[must_use]
    pub fn parse_header(record: &[u8]) -> Option<Self> {
        let value = record.strip_prefix(HEAD_HEADER)?;
        if value == UNBORN {
            return Some(Self::Unborn);
        }
        let valid = (OBJECT_NAME_BYTES_MIN..=OBJECT_NAME_BYTES_MAX).contains(&value.len())
            && value.iter().all(u8::is_ascii_hexdigit);
        valid.then(|| Self::Commit(String::from_utf8_lossy(value).into_owned()))
    }
}

/// What one path holds at one commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommittedText {
    /// The bytes of the file at that commit.
    File(Vec<u8>),
    /// The commit holds no entry at the path, so the file is new.
    Absent,
    /// The entry is no file, such as a directory or a submodule.
    NotFile,
}

/// One bounded read of the committed text of one path.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
///
/// use kvim_path::{WorktreeRelativePath, WorktreeRoot};
/// use kvim_workspace::{CommittedTextRequest, GIT_PROGRAM, GitHead};
///
/// let root = Arc::new(WorktreeRoot::open(std::env::current_dir()?)?);
/// let commit = GitHead::Commit("a".repeat(40));
/// let path = WorktreeRelativePath::new("src/lib.rs")?;
/// let request = CommittedTextRequest::new(Arc::clone(&root), &commit, path, 1 << 20)
///     .expect("the path holds no line break and the commit exists");
/// let command = request.command();
///
/// assert_eq!(command.program, GIT_PROGRAM);
/// assert_eq!(command.stdin, format!("{}:./src/lib.rs\n", "a".repeat(40)).into_bytes());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommittedTextRequest {
    policy: GitExecutionPolicy,
    name: Vec<u8>,
    bytes_max: usize,
}

impl CommittedTextRequest {
    /// Creates the read of `path` at `head`, below the worktree root.
    ///
    /// `bytes_max` is the limit of a buffer, so a longer text gives no marks.
    /// Returns `None` for an unborn `HEAD`, which holds no file, and for a
    /// path with a line break, which the batch input cannot name.
    #[must_use]
    pub fn new(
        root: Arc<WorktreeRoot>,
        head: &GitHead,
        path: WorktreeRelativePath,
        bytes_max: usize,
    ) -> Option<Self> {
        let GitHead::Commit(commit) = head else {
            return None;
        };
        let path = path.as_path().as_os_str().as_bytes();
        if path.contains(&b'\n') {
            return None;
        }
        // `./` names the path below the working directory, which is the
        // worktree root and can sit below the top level of the repository.
        let mut name = Vec::with_capacity(commit.len() + path.len() + 3);
        name.extend_from_slice(commit.as_bytes());
        name.extend_from_slice(b":./");
        name.extend_from_slice(path);
        Some(Self {
            policy: GitExecutionPolicy::new(root),
            name,
            bytes_max,
        })
    }

    /// Returns the bounded command of the read.
    #[must_use]
    pub fn command(&self) -> ProcessRequest {
        let mut request = self.policy.command(&BATCH_ARGUMENTS);
        request.stdin.extend_from_slice(&self.name);
        request.stdin.push(b'\n');
        // The header, the content, and the line ending after it.
        request.stdout_bound = OutputBound::Bytes(
            OBJECT_HEADER_BYTES_MAX
                .saturating_add(self.name.len())
                .saturating_add(self.bytes_max)
                .saturating_add(1),
        );
        // No deadline: a newer request or the exit ends the read (D-023).
        request.deadline = None;
        request
    }

    /// Turns the captured output into the committed text.
    ///
    /// # Errors
    ///
    /// Returns [`GitUnavailable::Refused`] when Git refused the command, which
    /// includes a root outside a repository, and when the answer is malformed
    /// or longer than the limit.
    pub fn publish(&self, output: &ProcessOutput) -> Result<CommittedText, GitUnavailable> {
        if output.status_code != Some(0) {
            return Err(GitUnavailable::Refused);
        }
        let stdout = output.stdout.as_slice();
        let end = stdout
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(GitUnavailable::Refused)?;
        let header = &stdout[..end];
        if header.ends_with(MISSING_SUFFIX) {
            return Ok(CommittedText::Absent);
        }
        let mut fields = header.rsplitn(3, |byte| *byte == b' ');
        let size = fields
            .next()
            .and_then(|size| str::from_utf8(size).ok())
            .and_then(|size| size.parse::<usize>().ok())
            .ok_or(GitUnavailable::Refused)?;
        let kind = fields.next().ok_or(GitUnavailable::Refused)?;
        if kind != b"blob" {
            return Ok(CommittedText::NotFile);
        }
        if size > self.bytes_max {
            return Err(GitUnavailable::OutputLimit);
        }
        let content = stdout
            .get(end + 1..end + 1 + size)
            .ok_or(GitUnavailable::Refused)?;
        Ok(CommittedText::File(content.to_vec()))
    }
}

#[cfg(test)]
#[path = "git_committed_tests.rs"]
mod tests;
