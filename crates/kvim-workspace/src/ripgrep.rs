//! The bounded ripgrep search of the search picker.
//!
//! The editor never runs `rg` itself. It builds one [`ProcessRequest`], the
//! bounded process service runs it, and [`parse_matches`] turns the captured
//! output into candidates. The parser is pure and defensive: a malformed line
//! is dropped, never a panic. See `docs/files.md`.

use crate::identity::metadata_identity;
use std::str;

use kvim_path::{ResolvedTargetState, WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{OutputBound, OutputOverflow, ProcessRequest};

use super::picker::{Candidate, PICKER_MATCH_CHARS_MAX};

/// The external command that the search picker runs.
pub const RIPGREP_PROGRAM: &str = "rg";

/// The largest number of matches that one search keeps.
///
/// Anchor: temporary until streamed process output (D-022).
pub const RIPGREP_MATCHES_MAX: usize = 1024;

/// The largest output that one search captures, in bytes.
///
/// Anchor: temporary until streamed process output (D-022).
pub const RIPGREP_OUTPUT_BYTES_MAX: usize = 1024 * 1024;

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

/// Returns the bounded command of one search.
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
    let mut request = ProcessRequest::new(
        RIPGREP_PROGRAM,
        OutputBound::Bytes(RIPGREP_OUTPUT_BYTES_MAX),
        OutputBound::Bytes(RIPGREP_OUTPUT_BYTES_MAX),
    );
    request.args = vec![
        "--line-number".into(),
        "--column".into(),
        "--no-heading".into(),
        // A path can hold a colon, so a NUL byte ends it.
        "--null".into(),
        "--color=never".into(),
        "--smart-case".into(),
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
    // The first matches are useful alone, so a large result is no failure.
    request.output_overflow = OutputOverflow::KeepPrefix;
    // The user ends a search with a new query or `Esc` (D-023).
    request
}

/// The candidates that one search output holds.
#[derive(Debug)]
pub struct ParsedMatches {
    /// The parsed candidates, at most [`RIPGREP_MATCHES_MAX`].
    pub candidates: Vec<Candidate>,
    /// Whether the parser dropped output: a record that the output limit cut,
    /// a malformed record, or a match above the bound.
    pub truncated: bool,
}

/// Turns the captured output of one search into candidates.
///
/// One result line holds the path, a NUL byte, and then the line, the column,
/// and the matched text, separated by colons. That is the output of
/// `rg --null`. The parser drops every line that does not hold those four
/// fields, every line that names line zero or column zero, and the text after
/// the last line break, because the output limit stopped inside that record.
/// It keeps at most [`RIPGREP_MATCHES_MAX`] matches and reports the
/// truncation. The caller adds the truncation that the process service
/// reports in `ProcessOutput::truncated`.
///
/// # Examples
///
/// ```
/// use std::fs;
///
/// use kvim_path::WorktreeRoot;
/// use kvim_workspace::parse_matches;
///
/// // The parser keeps only a match that names an existing file under the
/// // root, so the example owns one small worktree of its own.
/// let directory = std::env::temp_dir()
///     .join(format!("kvim-doc-parse-matches-{}", std::process::id()));
/// fs::create_dir_all(directory.join("src"))?;
/// fs::write(directory.join("src").join("main.rs"), "let value = 1;\n")?;
/// let root = WorktreeRoot::open(&directory)?;
///
/// let output = b"./src/main.rs\x0012:5:let value = 1;\nbroken line\n";
/// let parsed = parse_matches(&root, output);
/// assert_eq!(parsed.candidates.len(), 1, "the malformed line is dropped");
/// assert_eq!(parsed.candidates[0].row(), "main.rs:12  src  let value = 1;");
/// assert!(!parsed.truncated);
/// # fs::remove_dir_all(&directory)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn parse_matches(root: &WorktreeRoot, stdout: &[u8]) -> ParsedMatches {
    let mut candidates = Vec::new();
    let mut truncated = false;
    // `rg` ends every record with a line break, so the text after the last
    // one is a record that the output limit cut. Its fields can look complete.
    let complete = stdout
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(&[][..], |end| &stdout[..end]);
    for line in complete.split(|byte| *byte == b'\n') {
        // A line that is not UTF-8 names no path that the editor can open.
        let Ok(line) = str::from_utf8(line) else {
            continue;
        };
        let candidate = match parse_line(root, line) {
            Ok(Some(candidate)) => candidate,
            Ok(None) => continue,
            Err(()) => {
                truncated = true;
                continue;
            }
        };
        if candidates.len() >= RIPGREP_MATCHES_MAX {
            truncated = true;
            break;
        }
        candidates.push(candidate);
    }
    ParsedMatches {
        candidates,
        truncated,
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
