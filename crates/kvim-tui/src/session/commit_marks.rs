//! The reads and the differences that keep the commit marks of each buffer.
//!
//! The marks compare a buffer with its file at `HEAD` (`docs/changes.md`). The
//! last Git status snapshot names that commit. One process job reads the
//! committed text once for each buffer path and each `HEAD`, and one worker job
//! computes the difference for one buffer revision. The unit asks for each job
//! when the driver takes work, so each buffer holds at most one running job of
//! each kind. A newer revision or `HEAD` makes the stale state the waiting
//! request. The driver cancels a running job that a newer request replaced,
//! and the result of an obsolete job publishes nothing. The loop holds
//! paths, revisions, and texts only. It reads no file and runs no Git command.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use kvim_core::{BufferRevision, TextBuffer, line_difference};
use kvim_language::{WholeTextService, whole_text_service};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{ProcessOutput, ProcessRequest};
use kvim_workspace::{BufferId, Buffers, CommittedText, CommittedTextRequest, GitHead, GitStatus};
use tokio_util::sync::CancellationToken;

use crate::commit_marks::LineMarks;

/// The file and the commit that one committed text belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadKey {
    path: WorktreeRelativePath,
    head: GitHead,
}

/// What the commit holds for one buffer.
#[derive(Clone, Debug)]
enum Base {
    /// The committed text of the file.
    Text(Arc<TextBuffer>),
    /// The commit holds no such file, so every line is added.
    Absent,
    /// The read gave no text, so the buffer has no marks.
    Unknown,
}

/// The commit state of one buffer.
#[derive(Clone, Debug)]
struct BufferMarks {
    key: ReadKey,
    base: Base,
    /// The revision and the key that the marks describe.
    compared: Option<BufferRevision>,
    marks: Option<LineMarks>,
    /// The committed text that the marks compare with. The hunks of the
    /// marks name its lines.
    marks_base: Option<Arc<TextBuffer>>,
    /// The buffer revision whose lines the hunks of the marks name.
    marks_revision: Option<BufferRevision>,
}

/// The facts of the editor that a scan for the next job reads.
pub(super) struct ScanContext<'a> {
    pub(super) buffers: &'a Buffers,
    pub(super) root: &'a Arc<WorktreeRoot>,
    /// The Git state of one absolute path in the last status snapshot.
    pub(super) status: &'a dyn Fn(&Path) -> Option<GitStatus>,
    /// The large-file threshold. A longer committed text gives no marks.
    pub(super) text_bytes_max: usize,
}

/// The read of the committed text of one buffer.
pub(crate) struct CommitTextJob {
    buffer: BufferId,
    key: ReadKey,
    request: CommittedTextRequest,
}

impl CommitTextJob {
    /// Returns the bounded command of the read.
    pub(crate) fn command(&self) -> ProcessRequest {
        self.request.command()
    }

    /// Turns the captured output into the committed text of the buffer.
    ///
    /// The process service calls this off the event loop, so the text loads
    /// here. A text that does not load as a buffer gives no marks.
    pub(crate) fn publish(self, output: &ProcessOutput) -> CommitTextResult {
        let base = match self.request.publish(output) {
            Ok(CommittedText::File(bytes)) => String::from_utf8(bytes)
                .map_or(Base::Unknown, |text| {
                    Base::Text(Arc::new(TextBuffer::from_text(&text)))
                }),
            Ok(CommittedText::Absent) => Base::Absent,
            Ok(CommittedText::NotFile) | Err(_) => Base::Unknown,
        };
        CommitTextResult {
            buffer: self.buffer,
            key: self.key,
            base,
        }
    }
}

/// The committed text of one buffer, or the reason it has none.
pub(crate) struct CommitTextResult {
    buffer: BufferId,
    key: ReadKey,
    base: Base,
}

/// The difference of one buffer revision to its committed text.
pub(crate) struct CommitDifferenceJob {
    buffer: BufferId,
    key: ReadKey,
    revision: BufferRevision,
    base: Arc<TextBuffer>,
    text: TextBuffer,
}

impl CommitDifferenceJob {
    /// Replaces the snapshot by one that `copy` makes for a worker.
    ///
    /// A large buffer within the threshold reads its pages on the worker.
    #[must_use]
    pub(crate) fn with_worker_text(
        mut self,
        copy: impl FnOnce(BufferId, &TextBuffer) -> TextBuffer,
    ) -> Self {
        self.text = copy(self.buffer, &self.text);
        self
    }

    /// Computes the marks on a worker.
    ///
    /// A job that a newer request cancelled before it started computes
    /// nothing. Its result never publishes, so its marks stay empty.
    pub(crate) fn run(self, cancellation: &CancellationToken) -> CommitDifferenceResult {
        // The difference compares two ropes, so a large buffer reads its
        // text into one here. A page that no read returns gives no marks.
        let text = if self.text.is_large() {
            self.text
                .text()
                .ok()
                .map(|text| TextBuffer::from_text(&text))
        } else {
            Some(self.text)
        };
        let marks = match text {
            Some(text) if !cancellation.is_cancelled() => {
                let difference = line_difference(&self.base, &text);
                LineMarks::from_hunks(difference.hunks(), text.line_count())
            }
            Some(_) | None => LineMarks::Runs(Vec::new()),
        };
        CommitDifferenceResult {
            buffer: self.buffer,
            key: self.key,
            revision: self.revision,
            marks,
            base: self.base,
        }
    }
}

/// The marks of one buffer revision.
pub(crate) struct CommitDifferenceResult {
    buffer: BufferId,
    key: ReadKey,
    revision: BufferRevision,
    marks: LineMarks,
    base: Arc<TextBuffer>,
}

/// The running jobs that a newer request replaced, which the driver cancels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReplacedJobs {
    /// The read of a committed text is replaced.
    pub(crate) text: bool,
    /// The difference of a buffer revision is replaced.
    pub(crate) difference: bool,
}

/// The commit marks of every loaded buffer and the jobs that keep them.
#[derive(Debug, Default)]
pub(crate) struct CommitMarks {
    /// The commit of `HEAD` in the last status snapshot, or `None` while no
    /// snapshot named one. A workspace without a repository never names one.
    head: Option<GitHead>,
    buffers: BTreeMap<BufferId, BufferMarks>,
    /// The read that runs, with the buffer and the key that it reads.
    reading: Option<(BufferId, ReadKey)>,
    /// The difference that runs, with the buffer and the revision.
    comparing: Option<(BufferId, ReadKey, BufferRevision)>,
}

impl CommitMarks {
    /// Records the commit of `HEAD` of a published status snapshot.
    ///
    /// A new commit makes every committed text stale, so the next scan asks
    /// for each one again. The marks stay visible until then.
    pub(super) fn set_head(&mut self, head: Option<&GitHead>) {
        self.head = head.cloned();
    }

    /// Returns the marks of one buffer, or `None` while it has none.
    pub(crate) fn marks(&self, buffer: BufferId) -> Option<&LineMarks> {
        self.buffers.get(&buffer)?.marks.as_ref()
    }

    /// Returns the committed text that the marks of one buffer compare with.
    ///
    /// A file that the commit does not hold has none.
    pub(crate) fn marks_base(&self, buffer: BufferId) -> Option<&TextBuffer> {
        self.buffers.get(&buffer)?.marks_base.as_deref()
    }

    /// Returns the buffer revision whose lines the marks of one buffer name.
    ///
    /// The marks of an older revision stay visible until the next difference
    /// returns. Marks that add the whole file name no revision.
    pub(crate) fn marks_revision(&self, buffer: BufferId) -> Option<BufferRevision> {
        self.buffers.get(&buffer)?.marks_revision
    }

    /// Returns the next read of a committed text, while none runs.
    ///
    /// The scan also settles every buffer that needs no read: a closed buffer
    /// loses its marks, a buffer without a file of the workspace or with an
    /// ignored or unchecked file has none, and a new file is added as a whole.
    pub(super) fn take_text_job(&mut self, cx: &ScanContext<'_>) -> Option<CommitTextJob> {
        self.buffers.retain(|id, _| cx.buffers.get(*id).is_some());
        let Some(head) = self.head.clone() else {
            self.buffers.clear();
            return None;
        };
        let mut job = None;
        for id in cx.buffers.ids() {
            let Some(file) = cx.buffers.get(id) else {
                continue;
            };
            // A buffer above the threshold has no line difference, so it has
            // no commit marks. The rule follows the present size (D-046).
            let threshold = u64::try_from(cx.text_bytes_max).unwrap_or(u64::MAX);
            let place = file
                .target()
                .filter(|_| {
                    whole_text_service(WholeTextService::CommitMarks, file.text(), threshold)
                        .is_ok()
                })
                .and_then(|target| target.relative_path())
                .zip(file.path());
            let Some((path, absolute)) = place else {
                self.buffers.remove(&id);
                continue;
            };
            let status = (cx.status)(absolute);
            if matches!(status, Some(GitStatus::Ignored | GitStatus::NotChecked)) {
                self.buffers.remove(&id);
                continue;
            }
            let key = ReadKey {
                path: path.clone(),
                head: head.clone(),
            };
            let held = self.buffers.get(&id).is_some_and(|marks| marks.key == key);
            let running = self
                .reading
                .as_ref()
                .is_some_and(|(buffer, read)| *buffer == id && *read == key);
            if held || running {
                continue;
            }
            if head == GitHead::Unborn || status == Some(GitStatus::Untracked) {
                self.settle(id, key, Base::Absent);
                continue;
            }
            if self.reading.is_some() || job.is_some() {
                continue;
            }
            let request = CommittedTextRequest::new(
                Arc::clone(cx.root),
                &head,
                path.clone(),
                cx.text_bytes_max,
            );
            let Some(request) = request else {
                self.settle(id, key, Base::Unknown);
                continue;
            };
            self.reading = Some((id, key.clone()));
            job = Some(CommitTextJob {
                buffer: id,
                key,
                request,
            });
        }
        job
    }

    /// Returns the next difference of a buffer revision, while none runs.
    pub(super) fn take_difference_job(&mut self, buffers: &Buffers) -> Option<CommitDifferenceJob> {
        if self.comparing.is_some() {
            return None;
        }
        for (id, marks) in &self.buffers {
            let Base::Text(base) = &marks.base else {
                continue;
            };
            let Some(file) = buffers.get(*id) else {
                continue;
            };
            let revision = file.text().revision();
            if marks.compared == Some(revision) {
                continue;
            }
            self.comparing = Some((*id, marks.key.clone(), revision));
            return Some(CommitDifferenceJob {
                buffer: *id,
                key: marks.key.clone(),
                revision,
                base: Arc::clone(base),
                text: file.text().snapshot(),
            });
        }
        None
    }

    /// Ends each running job that a newer request replaced.
    ///
    /// A read is replaced when its buffer closed, or when the path or `HEAD`
    /// changed. A difference is replaced when its buffer closed, or when the
    /// revision or the committed text changed. The caller cancels the job of
    /// each kind that this names, so its result never publishes, and the next
    /// scan may start the newer job at once.
    pub(super) fn take_replaced(&mut self, buffers: &Buffers) -> ReplacedJobs {
        let text = self.reading.as_ref().is_some_and(|(buffer, key)| {
            let path = buffers
                .get(*buffer)
                .and_then(|file| file.target())
                .and_then(|target| target.relative_path());
            path != Some(&key.path) || self.head.as_ref() != Some(&key.head)
        });
        let difference = self
            .comparing
            .as_ref()
            .is_some_and(|(buffer, key, revision)| {
                let current = buffers.get(*buffer).map(|file| file.text().revision());
                let held = self.buffers.get(buffer).map(|marks| &marks.key);
                current != Some(*revision) || held != Some(key)
            });
        if text {
            self.reading = None;
        }
        if difference {
            self.comparing = None;
        }
        ReplacedJobs { text, difference }
    }

    /// Applies one committed text. Returns whether the marks changed.
    ///
    /// A result for a closed buffer, another path, or another `HEAD` is
    /// obsolete. The next scan asks for the current read.
    pub(super) fn apply_text(&mut self, result: CommitTextResult, buffers: &Buffers) -> bool {
        self.reading = None;
        let current = buffers
            .get(result.buffer)
            .and_then(|file| file.target())
            .and_then(|target| target.relative_path())
            .is_some_and(|path| *path == result.key.path);
        if !current || self.head.as_ref() != Some(&result.key.head) {
            return false;
        }
        let visible = !matches!(result.base, Base::Text(_));
        self.settle(result.buffer, result.key, result.base);
        visible
    }

    /// Records that the running read gave no result.
    ///
    /// The buffer keeps no marks for that key, so a read that fails is not
    /// asked again until the path or `HEAD` changes.
    pub(super) fn abandon_text(&mut self) {
        if let Some((buffer, key)) = self.reading.take() {
            self.settle(buffer, key, Base::Unknown);
        }
    }

    /// Applies the marks of one buffer revision. Returns whether they show.
    ///
    /// A result for an older revision or another committed text is obsolete.
    /// The next scan asks for the current revision.
    pub(super) fn apply_difference(
        &mut self,
        result: CommitDifferenceResult,
        buffers: &Buffers,
    ) -> bool {
        self.comparing = None;
        let revision = buffers
            .get(result.buffer)
            .map(|file| file.text().revision());
        let Some(marks) = self.buffers.get_mut(&result.buffer) else {
            return false;
        };
        if revision != Some(result.revision) || marks.key != result.key {
            return false;
        }
        marks.compared = Some(result.revision);
        marks.marks = Some(result.marks);
        marks.marks_base = Some(result.base);
        marks.marks_revision = Some(result.revision);
        true
    }

    /// Records that the running difference gave no result.
    ///
    /// The revision keeps its older marks and is not compared again.
    pub(super) fn abandon_difference(&mut self) {
        if let Some((buffer, key, revision)) = self.comparing.take()
            && let Some(marks) = self.buffers.get_mut(&buffer)
            && marks.key == key
        {
            marks.compared = Some(revision);
        }
    }

    /// Records the committed state of one buffer.
    fn settle(&mut self, buffer: BufferId, key: ReadKey, base: Base) {
        let (marks, marks_base, marks_revision) = match base {
            Base::Absent => (Some(LineMarks::AllAdded), None, None),
            Base::Unknown => (None, None, None),
            // The marks of the older text stay until the difference returns.
            Base::Text(_) => self
                .buffers
                .get(&buffer)
                .map_or((None, None, None), |held| {
                    (
                        held.marks.clone(),
                        held.marks_base.clone(),
                        held.marks_revision,
                    )
                }),
        };
        self.buffers.insert(
            buffer,
            BufferMarks {
                key,
                base,
                compared: None,
                marks,
                marks_base,
                marks_revision,
            },
        );
    }
}

#[cfg(test)]
#[path = "commit_marks_tests.rs"]
mod tests;
