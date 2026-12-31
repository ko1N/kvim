//! The blocking picker operations and their bounded previews.
//!
//! The file follows the pattern of [`FileRequest`](super::FileRequest): one
//! request holds every value that the operation needs, and one result holds the
//! complete candidate. The terminal event loop builds the request, the bounded
//! worker or process service runs it, and the event loop applies the result as
//! one state transition. See `docs/files.md` and `docs/responsiveness.md`.

use crate::identity::metadata_identity;
use cap_std::fs as cap_fs;
use std::io::{self, BufRead, BufReader};
use std::path;
use std::path::PathBuf;
use std::str;
use std::sync::Arc;

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use kvim_fuzzy::rank;
use kvim_path::{WorktreeConfinementError, WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{ProcessPart, ProcessRequest};
use kvim_ui::CandidateCoverage;

use super::picker::{Candidate, PreviewTarget};
use super::ripgrep::{MatchStream, ripgrep_command};
use super::walk::walk_files;
use crate::open::{OpenRefusal, open_regular};

/// The largest number of characters that one preview line keeps.
///
/// The value is the widest row that a terminal reports (`u16`), and it equals
/// `PICKER_MATCH_CHARS_MAX`, so a longer line is clipped with a mark.
pub const PREVIEW_LINE_CHARS_MAX: usize = 65_535;

/// The number of lines that the preview shows above the matched line.
pub const PREVIEW_CONTEXT_LINES: usize = 8;

/// The publication slot of one picker operation.
///
/// A newer request of one slot makes the older request of that slot obsolete.
/// See `docs/responsiveness.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerSlot {
    /// The candidates of the picker.
    Candidates,
    /// The preview of the selected row.
    Preview,
}

/// The file and the region that one preview shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewKey {
    /// The root capability used for the preview read.
    root: Arc<WorktreeRoot>,
    /// The validated path used for capability access.
    relative: WorktreeRelativePath,
    /// The root-derived absolute display path of the previewed file.
    path: PathBuf,
    /// The region of the file, and the line that the preview marks.
    target: PreviewTarget,
    /// The rows of the preview pane, which is the number of lines to read.
    rows: usize,
}

impl PreviewKey {
    /// Creates one preview identity below a root capability.
    #[must_use]
    pub fn new(
        root: Arc<WorktreeRoot>,
        relative: WorktreeRelativePath,
        target: PreviewTarget,
        rows: usize,
    ) -> Self {
        let path = root.as_path().join(relative.as_path());
        Self {
            root,
            relative,
            path,
            target,
            rows,
        }
    }

    /// Returns the root-derived absolute display path.
    #[must_use]
    pub fn path(&self) -> &path::Path {
        &self.path
    }

    /// Returns the number of rows of the preview pane.
    #[must_use]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Returns the region that the preview shows.
    #[must_use]
    pub const fn target(&self) -> PreviewTarget {
        self.target
    }
}

/// One bounded region of one file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Preview {
    /// The zero-based line of the first shown row.
    pub first_line: usize,
    /// The shown rows, at most the rows of the preview pane.
    pub lines: Vec<String>,
    /// Reports whether the character bound clipped a line of the preview.
    pub truncated: bool,
}

/// A rejected preview read.
#[derive(Debug, Error)]
pub enum PreviewError {
    /// The target did not remain confined to its worktree root.
    #[error("the preview target is not confined to the worktree")]
    Confinement(#[from] WorktreeConfinementError),
    /// The file could not be read.
    #[error("the file could not be read")]
    Read(#[source] io::Error),
    /// The file holds no UTF-8 text.
    #[error("the file holds no text")]
    Unsupported,
}

/// One blocking picker operation.
#[derive(Clone, Debug)]
pub enum PickerRequest {
    /// Collect the files of one workspace on the bounded worker service.
    Files {
        /// The workspace root capability that the walk starts at.
        root: Arc<WorktreeRoot>,
    },
    /// Search one workspace through the streamed process service.
    Search {
        /// The validated workspace root that the search covers.
        root: Arc<WorktreeRoot>,
        /// The query that the search sends to `rg`.
        query: String,
    },
    /// Rank the files of one walk against one query on the worker service.
    Rank {
        /// The files of the walk.
        listing: Arc<[Candidate]>,
        /// The query that ranks the files.
        query: String,
        /// The best rows that the picker keeps: the rows that the user reached
        /// and one screen more.
        rows: usize,
    },
    /// Read the region around one selected line on the worker service.
    Preview(PreviewKey),
}

/// The completed result of one picker operation.
#[derive(Debug)]
pub enum PickerResult {
    /// One candidate source finished.
    Candidates {
        /// The query that the search used, or an empty query for a walk.
        query: String,
        /// The collected candidates. The list is shared, so a rank reads it
        /// on the worker service without a copy.
        candidates: Arc<[Candidate]>,
        /// States whether the source stopped at one of its bounds.
        coverage: CandidateCoverage,
        /// The ignore files that the walk did not apply, because they exceed
        /// their byte bound. Each entry is the display path of one file.
        oversized_ignore_files: Vec<String>,
    },
    /// One part of the matches of one search.
    ///
    /// Each part adds its candidates to the list of its query. The last part
    /// holds `complete`.
    Matches {
        /// The query that the search used.
        query: String,
        /// The candidates of this part, in the order of the output.
        candidates: Vec<Candidate>,
        /// States whether the parser omitted a record of this part.
        coverage: CandidateCoverage,
        /// Whether the search ended with this part.
        complete: bool,
    },
    /// One rank of the files of a walk finished.
    Ranked {
        /// The query that ranked the files.
        query: String,
        /// The best rows, with the best first.
        candidates: Vec<Candidate>,
        /// The number of files that the query keeps.
        matched: usize,
        /// The number of files of the walk.
        total: usize,
    },
    /// One preview read finished.
    Preview {
        /// The selection that the preview describes.
        key: PreviewKey,
        /// The region, or the reason that the read failed.
        outcome: Result<Preview, PreviewError>,
    },
}

impl PickerRequest {
    /// Returns the publication slot of the request.
    #[must_use]
    pub const fn slot(&self) -> PickerSlot {
        match self {
            Self::Files { .. } | Self::Search { .. } | Self::Rank { .. } => PickerSlot::Candidates,
            Self::Preview(_) => PickerSlot::Preview,
        }
    }

    /// Returns the external command of a search, or `None` for a worker job.
    #[must_use]
    pub fn command(&self) -> Option<ProcessRequest> {
        match self {
            Self::Search { root, query } => Some(ripgrep_command(root, query)),
            Self::Files { .. } | Self::Rank { .. } | Self::Preview(_) => None,
        }
    }

    /// Runs one worker operation and returns its complete typed result.
    ///
    /// The call blocks. Run it on the bounded worker service only. The walk
    /// checks the cancellation token, so a superseded walk stops early.
    #[must_use]
    pub fn run(self, cancellation: &CancellationToken) -> PickerResult {
        match self {
            Self::Files { root } => {
                let outcome = walk_files(Arc::clone(&root), cancellation);
                let oversized_ignore_files = outcome
                    .oversized_ignore_files
                    .iter()
                    .map(|path| path.as_path().display().to_string())
                    .collect();
                PickerResult::Candidates {
                    oversized_ignore_files,
                    query: String::new(),
                    candidates: outcome
                        .files
                        .into_iter()
                        .map(|path| Candidate::file(&root, path))
                        .collect::<Vec<_>>()
                        .into(),
                    coverage: CandidateCoverage::from_truncated(outcome.truncated),
                }
            }
            Self::Rank {
                listing,
                query,
                rows,
            } => {
                let ranked = rank(
                    &query,
                    listing
                        .iter()
                        .map(|candidate| (candidate.name(), candidate.directory())),
                );
                PickerResult::Ranked {
                    query,
                    matched: ranked.len(),
                    total: listing.len(),
                    candidates: ranked
                        .iter()
                        .take(rows)
                        .filter_map(|index| listing.get(*index).cloned())
                        .collect(),
                }
            }
            Self::Preview(key) => {
                let outcome = read_preview(
                    &key.root,
                    &key.relative,
                    (key.target.line(), key.rows),
                    cancellation,
                );
                PickerResult::Preview { key, outcome }
            }
            Self::Search { query, .. } => {
                debug_assert!(
                    false,
                    "the event loop runs a search on the bounded process service"
                );
                PickerResult::Candidates {
                    query,
                    candidates: Arc::new([]),
                    coverage: CandidateCoverage::Complete,
                    oversized_ignore_files: Vec::new(),
                }
            }
        }
    }

    /// Splits a search into its command and the parser of its output.
    ///
    /// # Errors
    ///
    /// Returns the request itself when it is a worker job.
    pub fn into_search(self) -> Result<(ProcessRequest, SearchStream), Self> {
        match self {
            Self::Search { root, query } => Ok((
                ripgrep_command(&root, &query),
                SearchStream {
                    root,
                    query,
                    matches: MatchStream::default(),
                },
            )),
            other => Err(other),
        }
    }
}

/// The parser of one streamed search, which turns each part into a result.
#[derive(Debug)]
pub struct SearchStream {
    /// The root that the search covers.
    root: Arc<WorktreeRoot>,
    /// The query of the search.
    query: String,
    /// The lines that the parts completed so far.
    matches: MatchStream,
}

impl SearchStream {
    /// Turns one part of the search output into its typed result.
    ///
    /// A search that wrote nothing produces one empty and complete part, which
    /// is the normal result of a query without a match.
    pub fn publish(&mut self, part: ProcessPart) -> PickerResult {
        let (parsed, complete) = match part {
            ProcessPart::Output(bytes) => (self.matches.push(&self.root, &bytes), false),
            ProcessPart::End(_) => (self.matches.finish(&self.root), true),
        };
        PickerResult::Matches {
            query: self.query.clone(),
            candidates: parsed.candidates,
            coverage: CandidateCoverage::from_truncated(parsed.omitted),
            complete,
        }
    }
}

/// Reads the region around one line of one file.
///
/// The read goes line by line to the end of the region, which holds at most
/// `region.1` lines and ends `PREVIEW_CONTEXT_LINES` lines above `region.0`.
/// It clips every line at [`PREVIEW_LINE_CHARS_MAX`] characters, so a file of
/// any size costs the lines up to the region. A newer selection cancels the
/// read through `cancellation` (D-023).
///
/// The call blocks. Run it on the bounded worker service only.
///
/// # Errors
///
/// Returns [`PreviewError::Read`] for an unreadable file or a cancelled read,
/// and [`PreviewError::Unsupported`] for a file that holds no UTF-8 text.
pub fn read_preview(
    root: &WorktreeRoot,
    path: &WorktreeRelativePath,
    (line, rows): (usize, usize),
    cancellation: &CancellationToken,
) -> Result<Preview, PreviewError> {
    let resolved = root.resolve(path)?;
    let (file, opened) = open_regular(
        root.directory(),
        resolved.path().as_path(),
        cap_fs::OpenOptions::new().read(true),
    )
    .map_err(|refusal| match refusal {
        OpenRefusal::Directory | OpenRefusal::Special => PreviewError::Unsupported,
        OpenRefusal::Io(error) => PreviewError::Read(error),
    })?;
    let opened = metadata_identity(&opened);
    let first_line = line.saturating_sub(PREVIEW_CONTEXT_LINES);
    let mut reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut truncated = false;
    let mut index = 0_usize;
    while index < first_line.saturating_add(rows) {
        if cancellation.is_cancelled() {
            return Err(PreviewError::Read(io::ErrorKind::Interrupted.into()));
        }
        let Some(text) = read_clipped_line(&mut reader).map_err(PreviewError::Read)? else {
            break;
        };
        if index >= first_line {
            truncated |= text.clipped;
            lines.push(text.text?);
        } else if text.text.is_err() {
            return Err(PreviewError::Unsupported);
        }
        index += 1;
    }
    let current = root
        .directory()
        .metadata(resolved.path().as_path())
        .map_err(PreviewError::Read)?;
    if metadata_identity(&current) != opened {
        return Err(PreviewError::Confinement(
            WorktreeConfinementError::Replaced,
        ));
    }
    root.revalidate(path, &resolved)?;
    Ok(Preview {
        first_line,
        lines,
        truncated,
    })
}

/// One line of a file, clipped at [`PREVIEW_LINE_CHARS_MAX`] characters.
struct ClippedLine {
    /// The kept text, or the refusal of a line that holds no text.
    text: Result<String, PreviewError>,
    /// Whether the clip dropped characters.
    clipped: bool,
}

/// Reads the next line, or `None` at the end of the file.
///
/// The line keeps at most four bytes for each kept character, so one line of
/// any length costs a bounded buffer. A line that holds a zero byte or invalid
/// UTF-8 is no text.
fn read_clipped_line(reader: &mut impl BufRead) -> io::Result<Option<ClippedLine>> {
    let keep = PREVIEW_LINE_CHARS_MAX.saturating_mul(4);
    let mut bytes = Vec::new();
    let mut seen = false;
    let mut cut = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        seen = true;
        let end = available.iter().position(|byte| *byte == b'\n');
        let line = &available[..end.unwrap_or(available.len())];
        let room = keep.saturating_sub(bytes.len());
        bytes.extend_from_slice(&line[..line.len().min(room)]);
        cut |= line.len() > room;
        let used = end.map_or(line.len(), |end| end + 1);
        reader.consume(used);
        if end.is_some() {
            break;
        }
    }
    if !seen {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\r') && !cut {
        bytes.pop();
    }
    let unsupported = |bytes: &[u8]| bytes.contains(&0);
    if unsupported(&bytes) {
        return Ok(Some(ClippedLine {
            text: Err(PreviewError::Unsupported),
            clipped: false,
        }));
    }
    let text = match str::from_utf8(&bytes) {
        Ok(text) => Some(text),
        // The byte bound can stop inside one character, which leaves a valid
        // prefix. Every other failure names a file that holds no text.
        Err(error) if cut && error.error_len().is_none() => {
            str::from_utf8(&bytes[..error.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    let Some(text) = text else {
        return Ok(Some(ClippedLine {
            text: Err(PreviewError::Unsupported),
            clipped: false,
        }));
    };
    let mut chars = text.chars();
    let kept: String = chars.by_ref().take(PREVIEW_LINE_CHARS_MAX).collect();
    let clipped = cut || chars.next().is_some();
    Ok(Some(ClippedLine {
        text: Ok(kept),
        clipped,
    }))
}

#[cfg(test)]
#[path = "picker_request_tests.rs"]
mod tests;
