//! The external formatter declaration of one adapter, and one bounded run of it.
//!
//! A declaration is data: the program and its arguments in command order. The
//! editor runs what the declaration names and knows no formatter product.
//! Adding an external formatter therefore means adding one declaration to one
//! adapter, and nothing above the adapter boundary changes.
//!
//! An external formatter takes precedence over a formatting language server.
//! kvim sends a document-formatting request only while its adapter declares no
//! program. See `docs/language-services.md`.
//!
//! The editor never runs the program itself. It builds one [`ProcessRequest`],
//! the bounded process service of `kvim-runtime` runs it, and
//! [`FormatterRequest::publish`] turns the captured output into one formatted
//! document. See `docs/responsiveness.md`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str;

use kvim_core::{
    BufferRevision, BufferVersion, CharPosition, CharRange, EditTransaction, LineEnding,
    TextBuffer, TextChange,
};
use kvim_runtime::{OutputBound, ProcessInput, ProcessOutput, ProcessRequest, RuntimeError};
use kvim_settings::LARGE_FILE_BYTES;

use crate::DocumentText;
use crate::server::LanguageServerDeclaration;

/// The captured output of one formatter run, in bytes, for each stream.
///
/// The limit counts standard output and standard error separately. The
/// formatted text is one text in memory, so each stream holds the large-file
/// threshold.
///
/// Anchor: equal to the threshold of 20 MiB (D-046), checked by
/// `limit_relations`.
pub const FORMATTER_OUTPUT_BYTES_MAX: usize = LARGE_FILE_BYTES as usize;

/// One argument of an external formatter command.
///
/// A formatter that reads its rules from the file name needs the document path
/// although the document arrives on standard input. The declaration names the
/// place of that path, and the caller substitutes the path of its buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormatterArgument {
    /// The exact text of the argument.
    Literal(&'static str),
    /// The path of the document that the formatter reads on standard input.
    DocumentPath,
}

/// The external formatter of one language adapter.
///
/// # Examples
///
/// ```
/// use kvim_language::FormatterArgument;
///
/// let argument = FormatterArgument::DocumentPath;
/// assert_eq!(argument, FormatterArgument::DocumentPath);
///
/// # #[cfg(feature = "grammar-markdown")] {
/// use kvim_language::{LanguageAdapter, MarkdownAdapter};
/// let declaration = MarkdownAdapter::new()
///     .external_formatter()
///     .expect("the feature bundles Markdown with its formatter declaration");
/// assert_eq!(declaration.program, "prettier");
/// // `prettier` selects its parser from the file name of the document.
/// assert_eq!(declaration.args[1], FormatterArgument::DocumentPath);
/// # }
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FormatterDeclaration {
    /// The executable that formats one document.
    pub program: &'static str,
    /// The arguments of that executable, in command order.
    pub args: &'static [FormatterArgument],
}

impl FormatterDeclaration {
    /// Reports whether one adapter declares a valid external formatter.
    ///
    /// The declaration names a program. It has no argument count bound (D-022).
    /// The rules belong to `docs/language-services.md`, and a debug assertion of
    /// the request checks them once for each declaration.
    #[must_use]
    pub(super) const fn is_valid(&self) -> bool {
        !self.program.is_empty()
    }
}

/// Why one formatter changed no buffer content.
///
/// None of these states is a failure of the editor. The buffer stays exactly as
/// the user typed it, and the save that waited for the formatter still writes
/// that content. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormatterFailure {
    /// The host holds no such program.
    ///
    /// The editor names this state once for each session, because it never
    /// changes while the editor runs.
    NotInstalled,
    /// The formatter produced no usable document, for the stated cause.
    ///
    /// The program reported a non-zero exit code, wrote no text, wrote bytes
    /// that are not UTF-8, or wrote more than its output bound. The request may
    /// also have been cancelled or refused.
    Failed(FormatterFault),
    /// The buffer changed after the request.
    ///
    /// The answer describes content that the buffer no longer holds, so kvim
    /// discards it and keeps the content that the user typed.
    Obsolete,
}

/// The cause of a formatter run that produced no usable document.
///
/// The value is `Copy`, so it names the class of the failure and not the
/// operating-system error below it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FormatterFault {
    /// The program reported a non-zero exit code, or none.
    #[error("exit code {}", .0.map_or_else(|| "none".to_owned(), |code| code.to_string()))]
    ExitCode(Option<i32>),
    /// The program wrote bytes that are not UTF-8.
    #[error("the output is not UTF-8")]
    NotUtf8,
    /// The program wrote nothing for a buffer that holds text.
    #[error("the output is empty")]
    EmptyOutput,
    /// The formatted document is above the large-file threshold.
    #[error("the output is above the large-file threshold")]
    OutputTooLarge,
    /// The request was cancelled.
    #[error("the run was cancelled")]
    Cancelled,
    /// The request passed its deadline.
    #[error("the run passed its deadline")]
    Timeout,
    /// The worker that ran the formatter failed.
    #[error("the worker failed")]
    Worker,
    /// The process streams failed.
    #[error("the process streams failed")]
    ProcessIo,
    /// The program wrote more than its output bound.
    #[error("the output passed its bound")]
    OutputLimit,
    /// The process service refused the request.
    #[error("the process service refused the run")]
    Submission,
    /// The language server gave no formatting edits.
    #[error("the language server gave no edits")]
    NoAnswer,
}

impl FormatterFailure {
    /// Returns the formatter state of one runtime failure.
    ///
    /// A program that cannot start is a normal state: the editor names it once
    /// and stays usable without the formatter.
    #[must_use]
    pub const fn of(error: &RuntimeError) -> Self {
        match error {
            RuntimeError::ProcessSpawn(_) => Self::NotInstalled,
            RuntimeError::Cancelled => Self::Failed(FormatterFault::Cancelled),
            RuntimeError::Timeout => Self::Failed(FormatterFault::Timeout),
            RuntimeError::WorkerFailure(_) => Self::Failed(FormatterFault::Worker),
            RuntimeError::ProcessRead(_) | RuntimeError::ProcessWrite(_) => {
                Self::Failed(FormatterFault::ProcessIo)
            }
            RuntimeError::OutputLimit { .. } => Self::Failed(FormatterFault::OutputLimit),
        }
    }
}

/// One bounded run of the external formatter over one buffer revision.
///
/// # Examples
///
/// ```
/// use std::path::PathBuf;
///
/// use kvim_core::TextBuffer;
/// use kvim_language::{FormatterArgument, FormatterDeclaration, FormatterRequest};
/// use kvim_runtime::ProcessInput;
///
/// static DECLARATION: FormatterDeclaration = FormatterDeclaration {
///     program: "formatter",
///     args: &[FormatterArgument::DocumentPath],
/// };
/// let buffer = TextBuffer::from_text("text\n");
/// let request = FormatterRequest::new(
///     &DECLARATION,
///     PathBuf::from("/work/document.txt"),
///     buffer.revision(),
///     buffer.to_string(),
/// );
/// let command = request.command();
/// assert_eq!(command.program, "formatter");
/// // A worker of the process service builds the input.
/// let input = command.stdin_source.as_ref().and_then(ProcessInput::build);
/// assert_eq!(input.as_deref(), Some(&b"text\n"[..]));
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormatterRequest {
    /// The formatter that the adapter of the document declares.
    declaration: &'static FormatterDeclaration,
    /// The document that the formatter formats.
    path: PathBuf,
    /// The buffer revision that produced the content below.
    revision: BufferRevision,
    /// The exact buffer text of that version, which the process service
    /// builds on a worker.
    content: DocumentText,
    /// The directory that the program runs in, or `None` for the directory
    /// of this process.
    directory: Option<PathBuf>,
}

impl FormatterRequest {
    /// Creates one run of the declared formatter over one buffer version.
    ///
    /// `content` is the exact text of `version`, because the answer replaces
    /// that text. The caller reads both from the same buffer. A
    /// [`DocumentText::snapshot`] lets the process service build the text, so
    /// the caller never scans it.
    #[must_use]
    pub fn new(
        declaration: &'static FormatterDeclaration,
        path: PathBuf,
        revision: impl Into<BufferRevision>,
        content: impl Into<DocumentText>,
    ) -> Self {
        debug_assert!(declaration.is_valid(), "an adapter declares a program");
        Self {
            declaration,
            path,
            revision: revision.into(),
            content: content.into(),
            directory: None,
        }
    }

    /// Names the directory that the program runs in.
    ///
    /// A formatter that receives no path finds its project configuration from
    /// its working directory. The editor names the workspace root, which is
    /// the directory in which the user's Neovim runs its formatters, or the
    /// directory of a document outside the workspace. Without this call the
    /// program runs in the directory of the calling process.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::{Path, PathBuf};
    ///
    /// use kvim_core::TextBuffer;
    /// use kvim_language::{FormatterDeclaration, FormatterRequest};
    ///
    /// static DECLARATION: FormatterDeclaration = FormatterDeclaration {
    ///     program: "formatter",
    ///     args: &[],
    /// };
    /// let buffer = TextBuffer::from_text("text\n");
    /// let request = FormatterRequest::new(
    ///     &DECLARATION,
    ///     PathBuf::from("/work/project/document.txt"),
    ///     buffer.revision(),
    ///     buffer.to_string(),
    /// )
    /// .in_directory(PathBuf::from("/work/project"));
    /// assert_eq!(
    ///     request.command().current_dir.as_deref(),
    ///     Some(Path::new("/work/project"))
    /// );
    /// ```
    #[must_use]
    pub fn in_directory(mut self, directory: PathBuf) -> Self {
        self.directory = Some(directory);
        self
    }

    /// Returns the document that this run formats.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the complete buffer revision that this run formats.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the buffer version that this run formats.
    #[must_use]
    pub const fn version(&self) -> BufferVersion {
        self.revision.version()
    }

    /// Returns the bounded command of one formatter run.
    ///
    /// The command carries the exact buffer text on standard input, and it
    /// substitutes the document path for every path argument of the
    /// declaration.
    #[must_use]
    pub fn command(&self) -> ProcessRequest {
        let mut request = ProcessRequest::new(
            self.declaration.program,
            OutputBound::Bytes(FORMATTER_OUTPUT_BYTES_MAX),
            OutputBound::Bytes(FORMATTER_OUTPUT_BYTES_MAX),
        );
        request.args = self
            .declaration
            .args
            .iter()
            .map(|argument| match argument {
                FormatterArgument::Literal(text) => OsString::from(*text),
                FormatterArgument::DocumentPath => self.path.clone().into_os_string(),
            })
            .collect();
        let content = self.content.clone();
        request.stdin_source = Some(ProcessInput::new(move || {
            content.build().map(|text| text.as_bytes().to_vec())
        }));
        request.current_dir.clone_from(&self.directory);
        // The user ends a slow formatter with `Ctrl-C` (D-023).
        request.deadline = None;
        request
    }

    /// Turns the captured output of one formatter run into one document.
    ///
    /// `None` reports that the buffer already matches its formatter, so the
    /// answer changes nothing and records no undo step.
    ///
    /// # Errors
    ///
    /// Returns [`FormatterFailure::Failed`] when the program reported a
    /// non-zero exit code, wrote bytes that are not UTF-8, wrote no text
    /// although the buffer holds text, or wrote a document above the maximum
    /// file size of `text-model.md`.
    pub fn publish(
        &self,
        output: &ProcessOutput,
    ) -> Result<Option<FormattedDocument>, FormatterFailure> {
        // Every formatter reports a refusal through its exit code. No branch
        // reads the message text of its standard error.
        if output.status_code != Some(0) {
            return Err(FormatterFailure::Failed(FormatterFault::ExitCode(
                output.status_code,
            )));
        }
        let formatted = str::from_utf8(&output.stdout)
            .map_err(|_| FormatterFailure::Failed(FormatterFault::NotUtf8))?;
        // The process service built the input before the program started, so
        // this reads the same build. It runs on that service, not on the loop.
        let content = self
            .content
            .build()
            .ok_or(FormatterFailure::Failed(FormatterFault::ProcessIo))?;
        let content = &*content;
        // A program that writes nothing formatted nothing, so its answer would
        // empty a buffer that the user still holds.
        if formatted.is_empty() && !content.is_empty() {
            return Err(FormatterFailure::Failed(FormatterFault::EmptyOutput));
        }
        // The formatted document is one text in memory, which holds at most
        // the large-file threshold. See `docs/large-files.md`.
        if formatted.len() as u64 > LARGE_FILE_BYTES {
            return Err(FormatterFailure::Failed(FormatterFault::OutputTooLarge));
        }
        // The answer is new text, so it follows a buffer that ends every line
        // with CRLF. A buffer with mixed endings takes the answer as it is.
        let ending = LineEnding::detect(content);
        let uniform = ending.ending_lines(content) == content;
        let mut formatted = if uniform {
            ending.ending_lines(formatted).into_owned()
        } else {
            formatted.to_owned()
        };
        if !formatted.is_empty() && !formatted.ends_with('\n') {
            formatted.push_str(ending.as_str());
        }
        if formatted == content {
            return Ok(None);
        }
        Ok(Some(FormattedDocument {
            revision: self.revision,
            text: formatted,
        }))
    }
}

/// The document that one external formatter produced for one buffer revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormattedDocument {
    /// The buffer revision that produced the text below.
    revision: BufferRevision,
    /// The formatted document.
    text: String,
}

impl FormattedDocument {
    /// Returns the complete buffer revision that produced this document.
    #[must_use]
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Returns the buffer version that produced this document.
    #[must_use]
    pub const fn version(&self) -> BufferVersion {
        self.revision.version()
    }

    /// Returns the formatted document.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Builds one undoable transaction for the current buffer.
    ///
    /// The answer replaces the complete document, so one undo reverses a
    /// complete format.
    ///
    /// # Errors
    ///
    /// Returns [`FormatterFailure::Obsolete`] when the buffer changed after the
    /// request, because the answer then describes content that the buffer no
    /// longer holds.
    pub fn transaction(
        &self,
        buffer: &TextBuffer,
        cursor: CharPosition,
    ) -> Result<EditTransaction, FormatterFailure> {
        if buffer.revision() != self.revision {
            return Err(FormatterFailure::Obsolete);
        }
        let (Ok(start), Ok(end)) = (
            buffer.char_position(0),
            buffer.char_position(buffer.len_chars()),
        ) else {
            debug_assert!(
                false,
                "zero and the buffer length are always valid character positions"
            );
            return Err(FormatterFailure::Obsolete);
        };
        let Ok(range) = CharRange::new(start, end) else {
            debug_assert!(false, "zero never follows the length of the same buffer");
            return Err(FormatterFailure::Obsolete);
        };
        Ok(EditTransaction::single(
            cursor,
            TextChange::replace(range, self.text.clone()),
        ))
    }
}

/// The formatter that formats the buffers of one language adapter.
///
/// An external formatter takes precedence over a formatting server, so this
/// value names the one path that a format-on-save runs. See
/// `docs/language-services.md`.
#[derive(Clone, Copy)]
pub enum LanguageFormatter {
    /// An external program formats the buffer.
    External(&'static FormatterDeclaration),
    /// The declared language server formats the buffer.
    Server(&'static LanguageServerDeclaration),
}
