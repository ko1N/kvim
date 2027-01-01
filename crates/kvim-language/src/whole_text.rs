//! The services that need the complete text of a buffer, and their rule.
//!
//! A language server, the formatter, the commit marks, and the merge of an
//! outside change read the whole text at once. They follow the present size of
//! the buffer, not its storage (D-046): a whole file that grows above the
//! threshold loses them, and a large file that shrinks below it gets them back.
//! See `docs/large-files.md`.

use std::error;
use std::fmt;

use kvim_core::TextBuffer;

/// One service that reads the complete text of a buffer.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WholeTextService {
    /// The document of a language server, which gets the text in one message.
    LanguageServer,
    /// The external formatter, which reads the text from one pipe.
    Formatter,
    /// The marks of the difference to the committed text.
    CommitMarks,
    /// The merge of an outside change with unsaved lines.
    Merge,
}

impl fmt::Display for WholeTextService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::LanguageServer => "no language server",
            Self::Formatter => "no formatter",
            Self::CommitMarks => "no commit marks",
            Self::Merge => "no merge of outside changes",
        })
    }
}

/// Why a buffer has no service that reads its complete text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LargeTextCause {
    /// The buffer holds more bytes than the threshold.
    Above {
        /// The bytes that the buffer holds.
        bytes: u64,
    },
    /// The load of the large file runs, so its size is not known yet.
    Loading,
}

/// The typed refusal of one service for a buffer above the threshold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LargeTextRefusal {
    /// The refused service.
    pub service: WholeTextService,
    /// Why the buffer is too large for it.
    pub cause: LargeTextCause,
    /// The threshold of `files.large_file_bytes`.
    pub threshold: u64,
}

impl fmt::Display for LargeTextRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            service,
            cause,
            threshold,
        } = self;
        match cause {
            LargeTextCause::Above { bytes } => write!(
                formatter,
                "{service}: the buffer holds {bytes} bytes, above the large-file threshold of {threshold}"
            ),
            LargeTextCause::Loading => {
                write!(formatter, "{service}: the large file still loads")
            }
        }
    }
}

impl error::Error for LargeTextRefusal {}

/// Applies the present-size rule of one service to one buffer.
///
/// The measure is the file content of the buffer. A large file whose load
/// runs is refused, because its end is not known.
///
/// # Errors
///
/// Returns [`LargeTextRefusal`] when the buffer holds more than `threshold`
/// bytes or its load runs.
///
/// # Examples
///
/// ```
/// use kvim_core::TextBuffer;
/// use kvim_language::{LargeTextCause, WholeTextService, whole_text_service};
///
/// let buffer = TextBuffer::from_text("0123456789\n");
/// assert!(whole_text_service(WholeTextService::Formatter, &buffer, 11).is_ok());
///
/// let refusal = whole_text_service(WholeTextService::Formatter, &buffer, 10)
///     .expect_err("11 bytes are above 10");
/// assert_eq!(refusal.cause, LargeTextCause::Above { bytes: 11 });
/// assert!(refusal.to_string().starts_with("no formatter"));
/// ```
pub fn whole_text_service(
    service: WholeTextService,
    text: &TextBuffer,
    threshold: u64,
) -> Result<(), LargeTextRefusal> {
    let cause = if text.paged_text().is_some_and(|paged| paged.is_loading()) {
        LargeTextCause::Loading
    } else {
        let bytes = u64::try_from(text.logical_len_bytes()).unwrap_or(u64::MAX);
        if bytes <= threshold {
            return Ok(());
        }
        LargeTextCause::Above { bytes }
    };
    Err(LargeTextRefusal {
        service,
        cause,
        threshold,
    })
}

#[cfg(test)]
#[path = "whole_text_tests.rs"]
mod tests;
