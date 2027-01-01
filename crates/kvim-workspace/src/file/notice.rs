//! What one write tells the caller that started it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::durable::DurableOutcome;

/// What the worker of one write tells a caller that no longer waits for it.
///
/// The worker fills the backup copy before it changes the target, and it fills
/// the end when the write is over. A caller that gives up a write can therefore
/// name the copy and learn whether the write finished (D-024). Two values are
/// equal when they belong to one write.
#[derive(Clone, Debug, Default)]
pub struct WriteNotice(Arc<WriteFacts>);

#[derive(Debug, Default)]
struct WriteFacts {
    backup: OnceLock<PathBuf>,
    end: OnceLock<WriteEnd>,
    stop: AtomicBool,
}

/// How one write ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteEnd {
    /// The target holds the requested text.
    Committed,
    /// The target holds what it held before.
    NotWritten,
    /// Nothing proves what the target holds.
    Unknown,
}

impl WriteNotice {
    /// Returns the path of the backup copy, when the write made one.
    #[must_use]
    pub fn backup(&self) -> Option<&Path> {
        self.0.backup.get().map(PathBuf::as_path)
    }

    /// Records the backup copy, as the write in place does.
    #[doc(hidden)]
    pub fn record_backup(&self, path: PathBuf) {
        let _first = self.0.backup.set(path);
    }

    /// Returns how the write ended, or `None` while it runs or before it starts.
    #[must_use]
    pub fn end(&self) -> Option<WriteEnd> {
        self.0.end.get().copied()
    }

    /// Asks the worker to stop before the change reaches its commit point.
    ///
    /// A worker that never checks the flag ignores it, and a worker past its
    /// commit point finishes the change.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Release);
    }

    /// Reports whether a caller asked the worker to stop.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.0.stop.load(Ordering::Acquire)
    }

    /// Records that the request ended before it wrote.
    pub(crate) fn not_written(&self) {
        let _first = self.0.end.set(WriteEnd::NotWritten);
    }

    /// Records the first end of the write.
    pub(crate) fn finish<T, E>(&self, outcome: &DurableOutcome<T, E>) {
        let end = match outcome {
            DurableOutcome::Committed(_) => WriteEnd::Committed,
            DurableOutcome::Unchanged(_) => WriteEnd::NotWritten,
            DurableOutcome::Indeterminate(_) => WriteEnd::Unknown,
        };
        let _first = self.0.end.set(end);
    }
}

impl PartialEq for WriteNotice {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WriteNotice {}
