//! The complete text of one buffer version for a language service.
//!
//! The event loop must not scan a long text (`docs/large-files.md`). So it
//! hands a server open, a replacement, and a formatter run a snapshot of the
//! buffer, and a worker builds the text from it. A snapshot of a rope is one
//! pointer, and a snapshot of a large buffer reads its pages on that worker.

use std::fmt;
use std::sync::{Arc, OnceLock};

use tokio::task;

use kvim_core::TextBuffer;

/// The exact text of one buffer version, built where it is read.
///
/// Clones share one build, so each server of a language and the formatter
/// read the text once.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_language::DocumentText;
///
/// let text = DocumentText::snapshot(TextBuffer::from_text("one\n"));
/// assert!(text.built().is_none());
/// assert_eq!(text.build().as_deref(), Some("one\n"));
/// assert_eq!(text.built().as_deref(), Some("one\n"));
/// ```
#[derive(Clone)]
pub struct DocumentText(Arc<Source>);

/// The two ways to hold the text.
enum Source {
    /// The text itself.
    Built(Arc<str>),
    /// A snapshot and its build, once a worker ran it.
    Snapshot {
        text: Box<TextBuffer>,
        built: OnceLock<Option<Arc<str>>>,
    },
}

impl DocumentText {
    /// Holds a snapshot whose text a worker builds.
    ///
    /// A snapshot of a large buffer carries a page source that reads the
    /// file, and that source holds the cancellation of the build.
    #[must_use]
    pub fn snapshot(text: TextBuffer) -> Self {
        Self(Arc::new(Source::Snapshot {
            text: Box::new(text),
            built: OnceLock::new(),
        }))
    }

    /// Builds the text. The call can read a file, so only a worker calls it.
    ///
    /// `None` reports a page that could not be read or a cancelled read.
    #[must_use]
    pub fn build(&self) -> Option<Arc<str>> {
        match &*self.0 {
            Source::Built(text) => Some(Arc::clone(text)),
            Source::Snapshot { text, built } => built
                .get_or_init(|| whole_text(text).map(Arc::from))
                .clone(),
        }
    }

    /// Returns the text when it exists already, without a build.
    #[must_use]
    pub fn built(&self) -> Option<Arc<str>> {
        match &*self.0 {
            Source::Built(text) => Some(Arc::clone(text)),
            Source::Snapshot { built, .. } => built.get().cloned().flatten(),
        }
    }

    /// Builds the text on a blocking thread of the runtime.
    pub(crate) async fn resolve(&self) -> Option<Arc<str>> {
        if let Source::Built(text) = &*self.0 {
            return Some(Arc::clone(text));
        }
        let text = self.clone();
        task::spawn_blocking(move || text.build())
            .await
            .ok()
            .flatten()
    }
}

/// Returns the text that the buffer shows, with the line ending that a rope
/// keeps for a buffer without a line, as [`TextBuffer`] writes it.
fn whole_text(text: &TextBuffer) -> Option<String> {
    if text.is_large() {
        text.text().ok()
    } else {
        Some(text.to_string())
    }
}

impl From<Arc<str>> for DocumentText {
    fn from(text: Arc<str>) -> Self {
        Self(Arc::new(Source::Built(text)))
    }
}

impl From<String> for DocumentText {
    fn from(text: String) -> Self {
        Self::from(Arc::<str>::from(text))
    }
}

/// Two values are equal when they share one build or hold equal texts.
impl PartialEq for DocumentText {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || self
                .built()
                .zip(other.built())
                .is_some_and(|(left, right)| left == right)
    }
}

impl Eq for DocumentText {}

impl fmt::Debug for DocumentText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &*self.0 {
            Source::Built(text) => format!("{} bytes", text.len()),
            Source::Snapshot { built, .. } => match built.get() {
                Some(Some(text)) => format!("{} bytes from a snapshot", text.len()),
                Some(None) => "a failed snapshot".to_owned(),
                None => "a snapshot".to_owned(),
            },
        };
        formatter.debug_tuple("DocumentText").field(&state).finish()
    }
}

#[cfg(test)]
#[path = "document_text_tests.rs"]
mod tests;
