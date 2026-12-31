//! The streamed ripgrep search of the search picker.
//!
//! The editor never runs `rg` itself. It builds one [`ProcessRequest`], the
//! process service streams its output in parts, and [`MatchStream`] turns
//! each part into candidates. The parser is pure and defensive: a malformed line
//! is dropped, never a panic. See `docs/files.md`.

use crate::identity::metadata_identity;
use std::mem;
use std::str;

use kvim_path::{ResolvedTargetState, WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{OutputBound, ProcessRequest};

use super::picker::{Candidate, PICKER_MATCH_CHARS_MAX};

/// The external command that the search picker runs.
pub const RIPGREP_PROGRAM: &str = "rg";

/// The bytes of one part of the search output.
///
/// Anchor: a buffer size, not a limit (D-022). A part holds what one full pipe
/// of Linux holds, so one part takes the output that stopped the search.
pub const RIPGREP_PART_BYTES: usize = 64 * 1024;

/// The largest number of characters that one matched line keeps.
///
/// The value also reaches `rg`, which sends the start of a longer line and a
/// mark instead of omitting the line.
pub const RIPGREP_COLUMNS_MAX: usize = PICKER_MATCH_CHARS_MAX;

/// The number of fields that follow the path of one result line.
const POSITION_FIELDS: usize = 3;

/// The byte that `rg --null` writes after the path of one result line.
///
/// No path holds this byte, so a path that holds a colon stays one field.
const PATH_END: char = '\0';

/// The prefix that `rg` writes before every path of the current directory.
const CURRENT_DIRECTORY_PREFIX: &str = "./";

/// Returns the command of one search.
///
/// The command searches the workspace root and never reads standard input, so
/// the piped input of the process service cannot become its search target.
///
/// # Examples
///
/// ```
/// use kvim_path::WorktreeRoot;
/// use kvim_workspace::{RIPGREP_PROGRAM, ripgrep_command};
///
/// let root = WorktreeRoot::open(std::env::current_dir()?)?;
/// let command = ripgrep_command(&root, "needle");
/// assert_eq!(command.program, RIPGREP_PROGRAM);
/// assert_eq!(command.current_dir.as_deref(), Some(root.as_path()));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn ripgrep_command(root: &WorktreeRoot, query: &str) -> ProcessRequest {
    // The picker holds the parts that the user reached, so the output needs
    // no bound. `--no-messages` leaves only the fatal error of `rg`, which
    // ends the search.
    let mut request = ProcessRequest::new(
        RIPGREP_PROGRAM,
        OutputBound::Unbounded,
        OutputBound::Unbounded,
    );
    request.args = vec![
        "--line-number".into(),
        "--column".into(),
        "--no-heading".into(),
        // A path can hold a colon, so a NUL byte ends it.
        "--null".into(),
        "--color=never".into(),
        "--smart-case".into(),
        "--no-messages".into(),
        "--no-config".into(),
        "--no-follow".into(),
        "--no-ignore-parent".into(),
        "--no-ignore-global".into(),
        format!("--max-columns={RIPGREP_COLUMNS_MAX}").into(),
        "--max-columns-preview".into(),
        // The pattern follows an explicit flag, so a query that starts with a
        // hyphen stays a pattern.
        "--regexp".into(),
        query.into(),
        // The path is explicit, because `rg` reads standard input when it
        // receives none, and the process service always pipes standard input.
        ".".into(),
    ];
    request.current_dir = Some(root.as_path().to_path_buf());
    // The user ends a search with a new query or `Esc` (D-023).
    request
}

/// The candidates that one part of the search output holds.
#[derive(Debug)]
pub struct ParsedMatches {
    /// The parsed candidates, in the order of the output.
    pub candidates: Vec<Candidate>,
    /// Whether the parser omitted a record whose path escapes the root, names
    /// no file, or changed while the parser read it.
    pub omitted: bool,
}

/// Turns the streamed output of one search into candidates.
///
/// One result line holds the path, a NUL byte, and then the line, the column,
/// and the matched text, separated by colons. That is the output of
/// `rg --null`. The parser drops every line that does not hold those four
/// fields, and every line that names line zero or column zero.
///
/// A part can end inside a line, so the stream keeps that text until the next
/// part ends it. `rg --max-columns` bounds the text of a line, and the system
/// bounds its path, so the kept text has a bound too.
///
/// # Examples
///
/// ```
/// use std::fs;
///
/// use kvim_path::WorktreeRoot;
/// use kvim_workspace::MatchStream;
///
/// // The parser keeps only a match that names an existing file under the
/// // root, so the example owns one small worktree of its own.
/// let directory = std::env::temp_dir()
///     .join(format!("kvim-doc-match-stream-{}", std::process::id()));
/// fs::create_dir_all(directory.join("src"))?;
/// fs::write(directory.join("src").join("main.rs"), "let value = 1;\n")?;
/// let root = WorktreeRoot::open(&directory)?;
///
/// let mut stream = MatchStream::default();
/// // The first part ends inside the record, so it holds no candidate yet.
/// assert!(stream.push(&root, b"./src/main.rs\x0012:5:let").candidates.is_empty());
/// let parsed = stream.push(&root, b" value = 1;\nbroken line\n");
/// assert_eq!(parsed.candidates.len(), 1, "the malformed line is dropped");
/// assert_eq!(parsed.candidates[0].row(), "main.rs:12  src  let value = 1;");
/// assert!(!parsed.omitted);
/// assert!(stream.finish(&root).candidates.is_empty());
/// # fs::remove_dir_all(&directory)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Default)]
pub struct MatchStream {
    /// The text after the last line break of the parts so far.
    carry: Vec<u8>,
}

impl MatchStream {
    /// Parses each line that this part completes.
    pub fn push(&mut self, root: &WorktreeRoot, part: &[u8]) -> ParsedMatches {
        let Some(end) = part.iter().rposition(|byte| *byte == b'\n') else {
            self.carry.extend_from_slice(part);
            return ParsedMatches {
                candidates: Vec::new(),
                omitted: false,
            };
        };
        let mut complete = mem::take(&mut self.carry);
        complete.extend_from_slice(&part[..end]);
        self.carry.extend_from_slice(&part[end + 1..]);
        parse_lines(root, &complete)
    }

    /// Ends the output and drops the text after its last line break.
    ///
    /// `rg` ends every record with a line break, so such text is a record that
    /// the command did not finish. Its fields can look complete and open a
    /// wrong place, so the stream reports it as omitted.
    pub fn finish(&mut self, _root: &WorktreeRoot) -> ParsedMatches {
        let rest = mem::take(&mut self.carry);
        ParsedMatches {
            candidates: Vec::new(),
            omitted: !rest.is_empty(),
        }
    }
}

/// Parses complete result lines.
fn parse_lines(root: &WorktreeRoot, complete: &[u8]) -> ParsedMatches {
    let mut candidates = Vec::new();
    let mut omitted = false;
    for line in complete.split(|byte| *byte == b'\n') {
        // A line that is not UTF-8 names no path that the editor can open.
        let Ok(line) = str::from_utf8(line) else {
            continue;
        };
        match parse_line(root, line) {
            Ok(Some(candidate)) => candidates.push(candidate),
            Ok(None) => {}
            Err(()) => omitted = true,
        }
    }
    ParsedMatches {
        candidates,
        omitted,
    }
}

/// Returns the candidate of one result line, or `None` for a malformed line.
fn parse_line(root: &WorktreeRoot, line: &str) -> Result<Option<Candidate>, ()> {
    let Some((path, position)) = line.split_once(PATH_END) else {
        return Ok(None);
    };
    let mut fields = position.splitn(POSITION_FIELDS, ':');
    let Some(number) = fields.next() else {
        return Ok(None);
    };
    let Some(column) = fields.next() else {
        return Ok(None);
    };
    let Some(text) = fields.next() else {
        return Ok(None);
    };
    if path.is_empty() {
        return Ok(None);
    }
    // `rg` counts lines and columns from one, and the editor counts from zero.
    let Some(number) = number
        .parse::<usize>()
        .ok()
        .and_then(|value| value.checked_sub(1))
    else {
        return Ok(None);
    };
    let Some(column) = column
        .parse::<usize>()
        .ok()
        .and_then(|value| value.checked_sub(1))
    else {
        return Ok(None);
    };
    let relative = path.strip_prefix(CURRENT_DIRECTORY_PREFIX).unwrap_or(path);
    let relative = WorktreeRelativePath::new(relative).map_err(|_| ())?;
    let resolved = root.resolve(&relative).map_err(|_| ())?;
    if resolved.state() != ResolvedTargetState::Existing {
        return Err(());
    }
    let observed = root
        .directory()
        .metadata(resolved.path().as_path())
        .map_err(|_| ())?;
    if !observed.is_file() {
        return Err(());
    }
    let observed = metadata_identity(&observed);
    root.revalidate(&relative, &resolved).map_err(|_| ())?;
    let current = root
        .directory()
        .metadata(resolved.path().as_path())
        .map_err(|_| ())?;
    if metadata_identity(&current) != observed {
        return Err(());
    }
    Ok(Some(Candidate::matched(
        root,
        resolved.path().clone(),
        number,
        column,
        text,
    )))
}

#[cfg(test)]
#[path = "ripgrep_tests.rs"]
mod tests;
