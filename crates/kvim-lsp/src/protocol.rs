//! JSON-RPC framing, protocol limits, and workspace containment.
//! Adapted from ReviewGraph (MIT), src/analysis/lsp.rs.
//!
//! The code in this file speaks the Language Server Protocol (LSP) only. It
//! knows no language and no server product. A language adapter supplies the
//! program, the arguments, the language identifier, and the initialization
//! options as data. See `docs/language-services.md`.
//!
//! Every frame passes one bound. [`enforce`] applies each bound, so one rule
//! holds for the frame header and the frame body. A session has no cumulative
//! byte or message budget (D-022): a long session never reaches an end.

use std::fmt;
use std::marker::PhantomData;
use std::path::{Component, Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use kvim_path::{WorktreeRelativePath, WorktreeRoot};

/// The largest frame header that one message may carry, in bytes.
///
/// Anchor: the two header fields that the protocol defines. The length field
/// holds at most ten digits, because [`LSP_MESSAGE_BYTES_MAX`] has ten, and the
/// content type field has its one defined value.
pub const LSP_HEADER_BYTES_MAX: usize = "Content-Length: ".len()
    + 10
    + "\r\n".len()
    + "Content-Type: application/vscode-jsonrpc; charset=utf-8".len()
    + "\r\n".len()
    + "\r\n".len();

/// The largest frame body that one message may carry, in bytes.
///
/// Anchor: the protocol counts the body length in a signed 32-bit integer
/// (D-022). The reader allocates as the bytes arrive, so a header that names
/// more bytes than the server sends costs nothing.
pub const LSP_MESSAGE_BYTES_MAX: usize = 2_147_483_647;

/// The largest request identifier that one session sends.
///
/// Anchor: the protocol names an integer identifier in 32 bits (D-022). The
/// identifier after this one starts at 1 again and skips a pending request.
pub const LSP_REQUESTS_MAX: usize = 2_147_483_647;

/// The JSON-RPC error code that reports an unknown method.
const RPC_METHOD_NOT_FOUND: i64 = -32601;

/// The quantity that one protocol bound measures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LspBound {
    /// The size of one frame header, in bytes.
    HeaderBytes,
    /// The size of one frame body, in bytes.
    MessageBytes,
    /// The size of one frame body that kvim refused to write, in bytes.
    ///
    /// Nothing reached the stream, so the failure belongs to that one message
    /// and the session continues.
    OutgoingMessageBytes,
    /// The requests of one session that wait for an answer.
    Requests,
    /// The documents that one session holds open.
    OpenDocuments,
    /// The content changes of one document synchronization.
    ContentChanges,
    /// The related information entries of one diagnostic.
    RelatedInformation,
    /// The size of one declared diagnostic source name, in bytes.
    SourceBytes,
    /// The size of one diagnostic message, in bytes.
    DiagnosticMessageBytes,
    /// The size of the exact text of one changed document, in bytes.
    DocumentBytes,
    /// The protocol bytes that one server spends on one request.
    RequestBytes,
    /// The languages that one server declares.
    Languages,
    /// The edits of one formatting answer.
    FormatEdits,
    /// The size of one pulled result identifier, in bytes.
    ResultIdBytes,
    /// The size of a declared server executable, in bytes.
    ServerProgramBytes,
    /// The arguments in one server launch request.
    ServerArguments,
    /// The size of one server argument, in bytes.
    ServerArgumentBytes,
    /// The executable and all arguments of one launch request, in bytes.
    ServerCommandBytes,
    /// The language-server sessions that one project runs together.
    Sessions,
    /// The projects that one manager holds open together.
    Projects,
    /// The server processes of every open project of one manager.
    Processes,
    /// The result queue slots of one project, or of one complete manager.
    QueueCapacity,
}

/// A typed language-server transport, protocol, containment, or bounds failure.
///
/// No variant changes buffer content, a line mapping, or the cursor position. A
/// failure leaves the buffer editable.
#[derive(Debug, Error)]
pub enum LspError {
    /// No adapter of the registry owns the path.
    #[error("no language adapter supports the path")]
    UnsupportedPath,
    /// The adapter declares no language server.
    #[error("the language adapter declares no language server")]
    NoServerDeclared,
    /// The workspace holds no root marker of any declared server.
    ///
    /// The state is normal. The server was never meant to run in this
    /// workspace, so it starts no process and holds no session budget.
    #[error("this workspace uses no declared language server for the path")]
    UnusedInWorkspace,
    /// One project of that identity is already open in the manager.
    ///
    /// Project identity is caller-supplied, so two open projects can never take
    /// one identity and no event can name two projects.
    #[error("the project identity is already open")]
    ProjectOpen,
    /// Two servers of one project take one identity.
    ///
    /// Every request correlation reads project identity, server identity, and
    /// the request number, so two servers of one identity would route the answer
    /// of one server to the other.
    #[error("two servers of the project take one identity")]
    DuplicateServer,
    /// The server declaration contains an empty executable name.
    #[error("the language server executable is empty")]
    EmptyProgram,
    /// The declared server is not installed on this system.
    #[error("the language server executable is not installed")]
    NotInstalled,
    /// The launched executable is unavailable, with its operating-system cause.
    #[error("the language server executable is not installed")]
    Unavailable(#[source] std::io::Error),
    /// The server process could not start.
    #[error("the language server process could not start")]
    Spawn(#[source] std::io::Error),
    /// The transport failed.
    #[error("the language server transport failed")]
    Io(#[source] std::io::Error),
    /// The session stopped, so it accepts no further request.
    #[error("the language server session stopped")]
    Stopped,
    /// The bounded request queue of the session is full.
    #[error("the language server request queue is saturated")]
    Saturated,
    /// The client withdrew the request, and the server received
    /// `$/cancelRequest` when the request had reached it.
    ///
    /// A newer request of the same kind and the owner of the request both
    /// withdraw it. A later answer of the server is dropped.
    #[error("the language server request was cancelled")]
    Cancelled,
    /// The operation passed its deadline.
    #[error("the language server operation exceeded its deadline")]
    Timeout,
    /// The frame header or the frame body is malformed.
    #[error("the language server frame is malformed")]
    MalformedFrame,
    /// The message body is not the answer that the protocol requires.
    #[error("the language server response is malformed")]
    MalformedResponse,
    /// The message body is not valid JSON of the required shape.
    ///
    /// The source names the field or the position that the parser refused.
    #[error("the language server JSON is malformed")]
    Json(#[source] serde_json::Error),
    /// The server confirmed a position encoding that kvim never offered.
    #[error("the language server confirmed an unknown position encoding")]
    UnsupportedEncoding,
    /// One protocol position does not address a character boundary of its line.
    ///
    /// A column inside a character would build an edit that splits that
    /// character, and a line that the document does not hold addresses no text
    /// at all. kvim publishes no partial result, so the failure rejects the
    /// complete answer that carries the position.
    #[error("the language server position does not address a character boundary")]
    InvalidPosition,
    /// The server answered with a JSON-RPC error.
    ///
    /// The message lives inside one protocol message, which the message bound
    /// already limits. The display clips it.
    #[error(
        "the language server returned JSON-RPC error {code}: {}",
        clipped(message)
    )]
    Response {
        /// The JSON-RPC error code.
        code: i64,
        /// The message that the server gave, empty when it gave none.
        message: String,
    },
    /// The document is not open in this session.
    #[error("the document is not open in the language server session")]
    DocumentNotOpen,
    /// The buffer changed after the request, so the answer is obsolete.
    #[error("the language server result is obsolete")]
    StaleVersion,
    /// A path or a `file` URI falls outside the workspace root.
    #[error("the path is outside the workspace root")]
    PathEscape,
    /// A path, a URI, or a source is not UTF-8.
    #[error("the path or the source is not UTF-8")]
    Encoding,
    /// A Windows UNC path reached the URI conversion.
    #[error("UNC file paths are unsupported")]
    UnsupportedUncPath,
    /// The operation passed one bound. kvim publishes no partial result.
    #[error("the language server exceeded its {measure:?} limit of {limit}")]
    Bounds {
        /// The quantity that the bound measures.
        measure: LspBound,
        /// The limit that the operation passed.
        limit: usize,
        /// The measured value.
        actual: usize,
    },
}

/// The number of characters of a server message that one display keeps.
const RESPONSE_MESSAGE_DISPLAY_CHARS: usize = 200;

/// Clips one server message for display.
fn clipped(message: &str) -> String {
    let mut shown: String = message
        .chars()
        .take(RESPONSE_MESSAGE_DISPLAY_CHARS)
        .collect();
    if shown.len() < message.len() {
        shown.push('…');
    }
    shown
}

impl LspError {
    /// Reports whether this failure ends the session instead of one request.
    ///
    /// A transport failure, a malformed frame, a refused position encoding, or
    /// an exhausted cumulative budget leaves an existing message stream
    /// unusable. Launch-time [`LspError::Unavailable`] returns `false` because
    /// no session stream exists yet; startup supervision handles it separately.
    /// Every other failure belongs to one request, and the session continues.
    #[must_use]
    pub const fn is_fatal(&self) -> bool {
        match self {
            Self::Io(_)
            | Self::Spawn(_)
            | Self::Stopped
            | Self::MalformedFrame
            | Self::UnsupportedEncoding => true,
            Self::Bounds { measure, .. } => matches!(
                measure,
                LspBound::HeaderBytes | LspBound::MessageBytes | LspBound::Requests
            ),
            _ => false,
        }
    }
}

/// Rejects a value above one limit.
///
/// One helper applies every protocol bound, so no bound can be forgotten at one
/// call site while another enforces it.
pub fn enforce(actual: usize, limit: usize, measure: LspBound) -> Result<(), LspError> {
    if actual > limit {
        return Err(LspError::Bounds {
            measure,
            limit,
            actual,
        });
    }
    Ok(())
}

/// One position inside one document, as the editor measures it.
///
/// The column is a UTF-8 byte offset inside its line, which is the coordinate
/// that `core` validates. The value carries no protocol column, and it reaches
/// no wire message: the session converts it into a [`ProtocolPosition`] with
/// the position encoding that its handshake negotiated. See
/// `docs/language-services.md`.
///
/// # Examples
///
/// ```
/// use kvim_lsp::DocumentPosition;
///
/// let position = DocumentPosition::new(3, 8);
/// assert_eq!(position.line, 3);
/// assert_eq!(position.byte_column, 8);
/// ```
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DocumentPosition {
    /// The zero-based line index, as the protocol counts lines. LF, CRLF, and
    /// a lone carriage return each end one line.
    pub line: u32,
    /// The zero-based UTF-8 byte offset inside the line.
    pub byte_column: u32,
}

impl DocumentPosition {
    /// Creates a position from a line index and a byte column.
    #[must_use]
    pub const fn new(line: u32, byte_column: u32) -> Self {
        Self { line, byte_column }
    }
}

/// One position inside one document, as the protocol measures it.
///
/// The `character` field counts UTF-8 bytes or UTF-16 code units. Only the
/// position encoding that the handshake negotiated decides which unit it holds,
/// so the value means nothing without its session. The session converts every
/// value of this type at its own boundary, and no code above the session reads
/// a protocol column. See `docs/language-services.md`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProtocolPosition {
    /// The zero-based line index.
    pub line: u32,
    /// The zero-based column, in the negotiated position encoding.
    pub character: u32,
}

impl ProtocolPosition {
    /// Creates a position from a line index and a protocol column.
    #[must_use]
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

/// One range inside one document, as the protocol measures it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProtocolSpan {
    /// The first position of the range.
    pub start: ProtocolPosition,
    /// The position after the range.
    pub end: ProtocolPosition,
}

impl ProtocolSpan {
    /// Creates a range from two protocol positions.
    #[must_use]
    pub const fn new(start: ProtocolPosition, end: ProtocolPosition) -> Self {
        Self { start, end }
    }
}

/// One ascending range inside one document, as the editor measures it.
///
/// The order of two spans is the order of their start position, and then of
/// their end position, so a sorted list of spans reads from the first line to
/// the last one.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceSpan {
    /// The first position of the range.
    pub start: DocumentPosition,
    /// The position after the range.
    pub end: DocumentPosition,
}

impl SourceSpan {
    /// Creates a span from two positions.
    #[must_use]
    pub const fn new(start: DocumentPosition, end: DocumentPosition) -> Self {
        Self { start, end }
    }

    /// Reports whether the span covers one position.
    ///
    /// The end position lies after the range, so it belongs to the text that
    /// follows. An empty span covers its own start alone, so a marker without
    /// width still answers for the position that it marks.
    #[must_use]
    pub fn contains(&self, position: DocumentPosition) -> bool {
        if self.start == self.end {
            return position == self.start;
        }
        self.start <= position && position < self.end
    }

    /// Rejects a span that the exact source bytes do not hold.
    ///
    /// The check runs before kvim uses a server-supplied range, so a wrong or
    /// hostile answer cannot address text outside the buffer.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::MalformedResponse`] for a descending span or for a
    /// position outside the source, and [`LspError::Encoding`] for a source
    /// that is not UTF-8.
    pub fn validate(&self, source: &str) -> Result<(), LspError> {
        if self.end < self.start {
            return Err(LspError::MalformedResponse);
        }
        validate_position(source, self.start)?;
        validate_position(source, self.end)
    }
}

/// Rejects a position that the exact source bytes do not hold.
fn validate_position(source: &str, position: DocumentPosition) -> Result<(), LspError> {
    let line_index = usize::try_from(position.line).map_err(|_| LspError::MalformedResponse)?;
    let line = source
        .split('\n')
        .nth(line_index)
        .ok_or(LspError::MalformedResponse)?;
    // A line that ends with a carriage return keeps that byte addressable,
    // because the server counts the bytes that it received.
    let column = usize::try_from(position.byte_column).map_err(|_| LspError::MalformedResponse)?;
    if column > line.len() || !line.is_char_boundary(column) {
        return Err(LspError::MalformedResponse);
    }
    Ok(())
}

/// The absolute workspace root that contains every served document.
///
/// The root is the containment boundary of the session. kvim rejects a path or
/// a `file` URI outside it, in both directions. Containment names the remainder
/// below the root as one [`WorktreeRelativePath`], so the path rules and the
/// path bounds of `kvim-path` decide every served document.
///
/// The value is lexical and performs no input and no output, so a caller builds
/// it before the directory exists. A caller that already holds a filesystem
/// capability builds the same boundary from its root with
/// [`WorkspaceRoot::of_worktree`].
///
/// # Examples
///
/// ```
/// use std::path::{Path, PathBuf};
///
/// use kvim_lsp::WorkspaceRoot;
///
/// let root = WorkspaceRoot::new(PathBuf::from("/work/project")).expect("the path is absolute");
/// let uri = root.uri(Path::new("/work/project/src/main.rs")).expect("the path is contained");
/// assert_eq!(uri, "file:///work/project/src/main.rs");
/// assert!(root.uri(Path::new("/etc/passwd")).is_err());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceRoot(PathBuf);

impl WorkspaceRoot {
    /// Creates the containment boundary from an absolute path.
    ///
    /// The caller resolves the path before it calls this constructor, because
    /// the type performs no input and no output.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::PathEscape`] for a relative path or for a path with
    /// a `.` or `..` component.
    pub fn new(path: PathBuf) -> Result<Self, LspError> {
        if !path.is_absolute() {
            return Err(LspError::PathEscape);
        }
        reject_unsafe_components(&path)?;
        Ok(Self(path))
    }

    /// Creates the containment boundary of one opened worktree.
    ///
    /// The constructor never fails, because [`WorktreeRoot`] holds a
    /// canonical absolute path that carries no `.` and no `..` component.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use kvim_lsp::WorkspaceRoot;
    /// use kvim_path::WorktreeRoot;
    ///
    /// let worktree = WorktreeRoot::open("/work/project")?;
    /// let root = WorkspaceRoot::of_worktree(&worktree);
    /// assert_eq!(root.path(), worktree.as_path());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn of_worktree(root: &WorktreeRoot) -> Self {
        let path = root.as_path();
        debug_assert!(
            path.is_absolute() && reject_unsafe_components(path).is_ok(),
            "WorktreeRoot canonicalizes its path before it opens the capability"
        );
        Self(path.to_path_buf())
    }

    /// Returns the root path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Returns the `file` URI of the root.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`WorkspaceRoot::uri`].
    pub fn root_uri(&self) -> Result<String, LspError> {
        path_to_uri(&self.0)
    }

    /// Returns the `file` URI of one contained path.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::PathEscape`] when the path is relative, holds a `.`
    /// or `..` component, or falls outside the root.
    pub fn uri(&self, path: &Path) -> Result<String, LspError> {
        self.contain(path)?;
        path_to_uri(path)
    }

    /// Returns the `file` URI of one document below this root.
    ///
    /// The argument is already validated by `kvim-path`, so the call joins it
    /// to the root and never reads an ambient absolute path.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`WorkspaceRoot::uri`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::PathBuf;
    ///
    /// use kvim_lsp::WorkspaceRoot;
    /// use kvim_path::WorktreeRelativePath;
    ///
    /// let root = WorkspaceRoot::new(PathBuf::from("/work/project")).expect("the path is absolute");
    /// let document = WorktreeRelativePath::new("src/main.rs").expect("the path is relative");
    /// assert_eq!(
    ///     root.relative_uri(&document).expect("the path is contained"),
    ///     "file:///work/project/src/main.rs"
    /// );
    /// ```
    pub fn relative_uri(&self, path: &WorktreeRelativePath) -> Result<String, LspError> {
        self.uri(&self.0.join(path.as_path()))
    }

    /// Returns the contained path of one `file` URI.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::PathEscape`] for a URI with another scheme, a
    /// malformed escape, a traversal component, or a target outside the root.
    pub fn path_from_uri(&self, uri: &str) -> Result<PathBuf, LspError> {
        let path = uri_to_path(uri)?;
        self.contain(&path)?;
        Ok(path)
    }

    /// Returns the validated worktree-relative path of one contained document.
    ///
    /// The result addresses the document below one worktree capability, so a
    /// caller reaches the file without an ambient absolute path.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::PathEscape`] when the path is relative, names the
    /// root itself, holds a `.` or `..` component, passes one path bound of
    /// `kvim-path`, or falls outside the root.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::{Path, PathBuf};
    ///
    /// use kvim_lsp::WorkspaceRoot;
    ///
    /// let root = WorkspaceRoot::new(PathBuf::from("/work/project")).expect("the path is absolute");
    /// let relative = root
    ///     .relative_path(Path::new("/work/project/src/main.rs"))
    ///     .expect("the path is contained");
    /// assert_eq!(relative.as_path(), Path::new("src/main.rs"));
    /// ```
    pub fn relative_path(&self, path: &Path) -> Result<WorktreeRelativePath, LspError> {
        if !path.is_absolute() {
            return Err(LspError::PathEscape);
        }
        let relative = path
            .strip_prefix(&self.0)
            .map_err(|_| LspError::PathEscape)?;
        // Every rejected component, and every path bound, is one containment
        // failure of this root. The boundary reports one meaning, so no caller
        // branches on the shape of the rejected component.
        WorktreeRelativePath::new(relative).map_err(|_| LspError::PathEscape)
    }

    /// Rejects a path outside the root.
    fn contain(&self, path: &Path) -> Result<(), LspError> {
        // The root itself is contained, and it carries no relative remainder.
        if path == self.0 {
            return Ok(());
        }
        self.relative_path(path).map(|_| ())
    }
}

/// Returns the path of one `file` URI, inside or outside a workspace root.
///
/// A client that offers a target outside its root to a user reads it here, and
/// [`WorkspaceRoot::path_from_uri`] keeps the border for every other use.
///
/// # Errors
///
/// Returns [`LspError::PathEscape`] for a URI with another scheme, a relative
/// path, or a traversal component, and [`LspError::Encoding`] or
/// [`LspError::MalformedResponse`] for a malformed escape.
///
/// # Examples
///
/// ```
/// use std::path::PathBuf;
///
/// use kvim_lsp::file_uri_path;
///
/// assert_eq!(file_uri_path("file:///usr/lib/a.rs")?, PathBuf::from("/usr/lib/a.rs"));
/// assert!(file_uri_path("file:///usr/../etc/a").is_err());
/// assert!(file_uri_path("https://example.com/a.rs").is_err());
/// # Ok::<(), kvim_lsp::LspError>(())
/// ```
pub fn file_uri_path(uri: &str) -> Result<PathBuf, LspError> {
    let path = uri_to_path(uri)?;
    reject_unsafe_components(&path)?;
    Ok(path)
}

/// Returns the `file` URI of one absolute path, inside or outside a root.
///
/// A client that serves a document outside its root names it here, such as
/// the source of a dependency that a definition answer named.
/// [`WorkspaceRoot::uri`] keeps the border for every other use.
///
/// # Errors
///
/// Returns [`LspError::PathEscape`] for a relative path and for a path with a
/// traversal or a current-directory component.
///
/// # Examples
///
/// ```
/// use std::path::Path;
///
/// use kvim_lsp::file_path_uri;
///
/// assert_eq!(file_path_uri(Path::new("/usr/lib/a b.rs"))?, "file:///usr/lib/a%20b.rs");
/// assert!(file_path_uri(Path::new("lib/a.rs")).is_err());
/// assert!(file_path_uri(Path::new("/usr/../etc/a")).is_err());
/// # Ok::<(), kvim_lsp::LspError>(())
/// ```
pub fn file_path_uri(path: &Path) -> Result<String, LspError> {
    reject_unsafe_components(path)?;
    path_to_uri(path)
}

/// Rejects a path that holds a traversal or a current-directory component.
fn reject_unsafe_components(path: &Path) -> Result<(), LspError> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(LspError::PathEscape);
    }
    Ok(())
}

#[cfg(unix)]
fn path_to_uri(path: &Path) -> Result<String, LspError> {
    use std::os::unix::ffi::OsStrExt;

    if !path.is_absolute() {
        return Err(LspError::PathEscape);
    }
    Ok(format!(
        "file://{}",
        percent_encode(path.as_os_str().as_bytes())
    ))
}

#[cfg(windows)]
fn path_to_uri(path: &Path) -> Result<String, LspError> {
    let path = windows_local_path(path)?;
    let path = path.to_str().ok_or(LspError::Encoding)?.replace('\\', "/");
    Ok(format!("file:///{}", percent_encode(path.as_bytes())))
}

#[cfg(windows)]
fn windows_local_path(path: &Path) -> Result<PathBuf, LspError> {
    use std::path::Prefix;

    if !path.is_absolute() {
        return Err(LspError::PathEscape);
    }
    match path.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)) =>
        {
            Err(LspError::UnsupportedUncPath)
        }
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {
            Ok(path.to_path_buf())
        }
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_)) => {
            let path = path.to_str().ok_or(LspError::Encoding)?;
            let path = path.strip_prefix(r"\\?\").ok_or(LspError::Encoding)?;
            Ok(PathBuf::from(path))
        }
        _ => Err(LspError::Encoding),
    }
}

#[cfg(unix)]
fn uri_to_path(uri: &str) -> Result<PathBuf, LspError> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let encoded = uri.strip_prefix("file://").ok_or(LspError::PathEscape)?;
    if !encoded.starts_with('/') {
        return Err(LspError::PathEscape);
    }
    Ok(PathBuf::from(OsString::from_vec(percent_decode(encoded)?)))
}

#[cfg(windows)]
fn uri_to_path(uri: &str) -> Result<PathBuf, LspError> {
    use std::path::Prefix;

    let encoded = uri.strip_prefix("file://").ok_or(LspError::PathEscape)?;
    let encoded = encoded
        .strip_prefix('/')
        .ok_or(LspError::UnsupportedUncPath)?;
    if encoded.starts_with('/') {
        return Err(LspError::UnsupportedUncPath);
    }
    let decoded = percent_decode(encoded)?;
    let decoded = std::str::from_utf8(&decoded).map_err(|_| LspError::Encoding)?;
    let bytes = decoded.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'/' {
        return Err(LspError::PathEscape);
    }
    let absolute = PathBuf::from(decoded.replace('/', "\\"));
    match absolute.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)) =>
        {
            Err(LspError::UnsupportedUncPath)
        }
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => Ok(absolute),
        _ => Err(LspError::PathEscape),
    }
}

/// Escapes every byte that a `file` URI path may not carry unescaped.
fn percent_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len());
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'/' | b':' | b'-' | b'.' | b'_' | b'~')
        {
            encoded.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Decodes the escapes of a `file` URI path.
fn percent_decode(value: &str) -> Result<Vec<u8>, LspError> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let Some(hex) = bytes.get(index + 1..index + 3) else {
            return Err(LspError::PathEscape);
        };
        let high = hex_value(hex[0]).ok_or(LspError::PathEscape)?;
        let low = hex_value(hex[1]).ok_or(LspError::PathEscape)?;
        decoded.push((high << 4) | low);
        index += 3;
    }
    Ok(decoded)
}

/// Returns the value of one hexadecimal digit.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// One JSON-RPC message of any kind.
#[derive(Debug, Deserialize)]
pub struct RpcEnvelope {
    /// The protocol version, which must be `2.0`.
    pub jsonrpc: String,
    /// The identity of a request or of a response.
    #[serde(default)]
    pub id: Option<RpcId>,
    /// The method of a request or of a notification.
    #[serde(default)]
    pub method: Option<String>,
    /// The unparsed parameters of a request or of a notification.
    #[serde(default, deserialize_with = "deserialize_present_raw")]
    pub params: Option<Box<RawValue>>,
    /// The unparsed result of a response.
    #[serde(default, deserialize_with = "deserialize_present_raw")]
    pub result: Option<Box<RawValue>>,
    /// The error of a response.
    #[serde(default)]
    pub error: Option<RpcResponseError>,
}

/// Keeps an explicit JSON `null` distinct from an absent member.
///
/// A `shutdown` response carries `"result": null`, and the protocol requires
/// that exact answer.
fn deserialize_present_raw<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

/// The identity of one JSON-RPC request or response.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum RpcId {
    /// An unsigned number, which is the form that kvim sends.
    Unsigned(u64),
    /// A signed number, which a server may send.
    Signed(i64),
    /// A text identity, which a server may send.
    String(String),
}

/// `ContentModified` of the protocol: the document changed inside the server
/// while it answered.
pub const LSP_CONTENT_MODIFIED: i64 = -32_801;

/// `ServerCancelled` of the protocol: the server gave up a request on its own.
pub const LSP_SERVER_CANCELLED: i64 = -32_802;

/// The error member of one JSON-RPC response.
#[derive(Debug, Deserialize)]
pub struct RpcResponseError {
    /// The stable JSON-RPC or LSP error code.
    pub code: i64,
    /// The message of the server, empty when it gave none.
    #[serde(default)]
    pub message: String,
    /// The unparsed details of the error.
    #[serde(default)]
    pub data: Option<Box<RawValue>>,
}

impl RpcResponseError {
    /// Returns the failure that this error member reports.
    #[must_use]
    pub fn to_error(&self) -> LspError {
        LspError::Response {
            code: self.code,
            message: self.message.clone(),
        }
    }

    /// Reports whether a server that cancelled a diagnostic request wants it
    /// again.
    ///
    /// The protocol asks for the request again unless the details name
    /// `retriggerRequest` as `false`.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_lsp::{LSP_SERVER_CANCELLED, RpcResponseError};
    ///
    /// let error: RpcResponseError =
    ///     serde_json::from_str(r#"{"code":-32802,"data":{"retriggerRequest":false}}"#)?;
    /// assert_eq!(error.code, LSP_SERVER_CANCELLED);
    /// assert!(!error.retriggers());
    /// # Ok::<(), serde_json::Error>(())
    /// ```
    #[must_use]
    pub fn retriggers(&self) -> bool {
        #[derive(Deserialize)]
        struct Details {
            #[serde(rename = "retriggerRequest")]
            retrigger_request: Option<bool>,
        }
        self.data
            .as_deref()
            .and_then(|data| serde_json::from_str::<Details>(data.get()).ok())
            .and_then(|details| details.retrigger_request)
            != Some(false)
    }
}

/// Writes bounded JSON-RPC frames to one server.
///
/// The writer owns the request identity counter and the set of requests that
/// wait for an answer. The identity starts at 1 and rises to
/// [`LSP_REQUESTS_MAX`]. Then it starts at 1 again and skips a pending
/// request, so a long session never reaches an end.
///
/// # Examples
///
/// ```
/// use kvim_lsp::ProtocolWriter;
/// use serde_json::json;
///
/// let runtime = tokio::runtime::Builder::new_current_thread().build()?;
/// let framed = runtime.block_on(async {
///     let mut sent = Vec::new();
///     let mut writer = ProtocolWriter::new(&mut sent);
///
///     // Identities start at one and rise, so a caller can match a response.
///     assert_eq!(writer.request("initialize", json!({})).await?, 1);
///     assert_eq!(writer.request("shutdown", json!({})).await?, 2);
///
///     Ok::<_, kvim_lsp::LspError>(String::from_utf8(sent).expect("the frames are text"))
/// })?;
///
/// assert!(framed.starts_with("Content-Length: "));
/// assert!(framed.contains("\"method\":\"initialize\""));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct ProtocolWriter<W> {
    stream: W,
    next_id: u64,
    /// The identities that wait for an answer. A caller settles one when its
    /// answer arrives or when it cancels the request.
    outstanding: std::collections::BTreeSet<u64>,
}

impl<W> ProtocolWriter<W>
where
    W: AsyncWrite + Unpin,
{
    /// Creates a writer over one server input stream.
    pub const fn new(stream: W) -> Self {
        Self {
            stream,
            next_id: 1,
            outstanding: std::collections::BTreeSet::new(),
        }
    }

    /// Records that one request no longer waits for an answer.
    ///
    /// The identity can come back after the counter wrapped around.
    pub fn settle(&mut self, id: u64) {
        self.outstanding.remove(&id);
    }

    /// Takes the next identity that no pending request holds.
    fn take_id(&mut self) -> Result<u64, LspError> {
        if self.outstanding.len() >= LSP_REQUESTS_MAX {
            return Err(LspError::Bounds {
                measure: LspBound::Requests,
                limit: LSP_REQUESTS_MAX,
                actual: self.outstanding.len(),
            });
        }
        let last = u64::try_from(LSP_REQUESTS_MAX).unwrap_or(u64::MAX);
        loop {
            let id = self.next_id;
            self.next_id = if id >= last { 1 } else { id + 1 };
            if !self.outstanding.contains(&id) {
                self.outstanding.insert(id);
                return Ok(id);
            }
        }
    }

    /// Sends one request and returns its identity.
    ///
    /// The caller matches the identity against a later response, because the
    /// session reads every message in one place.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::Bounds`] for a body above the message bound, and
    /// [`LspError::Io`] when the transport fails.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<u64, LspError> {
        let id = self.take_id()?;
        if let Err(error) = self
            .write(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .await
        {
            self.settle(id);
            return Err(error);
        }
        Ok(id)
    }

    /// Sends one notification, which expects no answer.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`ProtocolWriter::request`] except the request
    /// budget.
    pub async fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    /// Accepts one server request that needs no value, such as the creation of
    /// one work-done progress token.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`ProtocolWriter::notify`].
    pub async fn accept_server_request(&mut self, id: RpcId) -> Result<(), LspError> {
        self.answer_server_request(id, Value::Null).await
    }

    /// Answers one server request with a value, such as the workspace
    /// configuration that a server asks for.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`ProtocolWriter::notify`].
    pub async fn answer_server_request(
        &mut self,
        id: RpcId,
        result: Value,
    ) -> Result<(), LspError> {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await
    }

    /// Answers one unsolicited server request, so the server does not stall.
    ///
    /// kvim implements no server-to-client request, so it reports the method as
    /// unknown instead of leaving the request unanswered.
    ///
    /// # Errors
    ///
    /// Returns the failures of [`ProtocolWriter::notify`].
    pub async fn reject_server_request(&mut self, id: RpcId) -> Result<(), LspError> {
        self.write(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": RPC_METHOD_NOT_FOUND,
                "message": "server requests are not supported",
            }
        }))
        .await
    }

    async fn write(&mut self, value: &Value) -> Result<(), LspError> {
        let body = serde_json::to_vec(value).map_err(LspError::Json)?;
        enforce(
            body.len(),
            LSP_MESSAGE_BYTES_MAX,
            LspBound::OutgoingMessageBytes,
        )?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        // One buffer holds the complete frame, so the queue of a session takes
        // a frame in one piece and its writer task never sends half of one.
        let mut frame = header.into_bytes();
        frame.extend_from_slice(&body);
        self.stream.write_all(&frame).await.map_err(LspError::Io)?;
        self.stream.flush().await.map_err(LspError::Io)?;
        Ok(())
    }
}

/// Reads JSON-RPC frames from one server.
///
/// The type stays inside this crate. [`ServerProcess`] owns the only reader of
/// one session, and a consumer that frames its own stream calls
/// [`read_frame`].
///
/// [`ServerProcess`]: crate::ServerProcess
pub(crate) struct ProtocolReader<R> {
    stream: R,
}

impl<R> ProtocolReader<R>
where
    R: AsyncRead + Unpin,
{
    /// Creates a reader over one server output stream.
    pub const fn new(stream: R) -> Self {
        Self { stream }
    }

    /// Reads the next message.
    ///
    /// The call is not cancel safe, because a dropped future can leave a
    /// partial frame in the stream. The session therefore reads in one task
    /// that no `select` interrupts.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::Io`] when the stream ends or fails,
    /// [`LspError::MalformedFrame`] for a bad header, and [`LspError::Bounds`]
    /// above the header or the message bound.
    pub async fn read_envelope(&mut self) -> Result<RpcEnvelope, LspError> {
        let body = read_frame(&mut self.stream).await?;
        let envelope: RpcEnvelope = serde_json::from_slice(&body).map_err(LspError::Json)?;
        if envelope.jsonrpc != "2.0" {
            return Err(LspError::MalformedResponse);
        }
        Ok(envelope)
    }
}

/// Reads one frame and bounds the header and the body separately.
///
/// A split header or a split body is normal on a pipe, so the reader collects
/// the header byte by byte and then reads the exact body length. The body
/// buffer grows as the bytes arrive, so a header that names more bytes than the
/// server sends allocates nothing.
///
/// # Examples
///
/// ```
/// use kvim_lsp::{LspError, read_frame};
///
/// let runtime = tokio::runtime::Builder::new_current_thread().build()?;
/// runtime.block_on(async {
///     let body = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
///     let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
///
///     let first = read_frame(&mut frame.as_bytes()).await?;
///     assert_eq!(first, body.as_bytes());
///
///     // A stream that ends inside the body is an error, not a short frame.
///     let cut = &frame.as_bytes()[..frame.len() - 1];
///     assert!(matches!(read_frame(&mut &*cut).await, Err(LspError::Io(_))));
///
///     Ok::<(), LspError>(())
/// })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub async fn read_frame<R>(reader: &mut R) -> Result<Vec<u8>, LspError>
where
    R: AsyncRead + Unpin,
{
    let mut header = Vec::with_capacity(64);
    loop {
        let byte = reader.read_u8().await.map_err(LspError::Io)?;
        header.push(byte);
        enforce(header.len(), LSP_HEADER_BYTES_MAX, LspBound::HeaderBytes)?;
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = std::str::from_utf8(&header).map_err(|_| LspError::MalformedFrame)?;
    let mut length = None;
    for line in header_text[..header_text.len() - 4].split("\r\n") {
        let Some((name, value)) = line.split_once(':') else {
            return Err(LspError::MalformedFrame);
        };
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(LspError::MalformedFrame);
            }
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| LspError::MalformedFrame)?,
            );
        }
    }
    let length = length.ok_or(LspError::MalformedFrame)?;
    enforce(length, LSP_MESSAGE_BYTES_MAX, LspBound::MessageBytes)?;
    let mut body = Vec::new();
    let wanted = u64::try_from(length).map_err(|_| LspError::MalformedFrame)?;
    let read = (&mut *reader)
        .take(wanted)
        .read_to_end(&mut body)
        .await
        .map_err(LspError::Io)?;
    if read != length {
        return Err(LspError::Io(std::io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(body)
}

/// The remaining elements that one group of nested arrays may hold.
///
/// Nested arrays share one budget, so a server cannot allocate without limit by
/// splitting many elements over many short arrays.
pub struct ArrayBudget {
    remaining: usize,
    limit: usize,
    exceeded: Option<(usize, usize)>,
}

impl ArrayBudget {
    /// Creates a budget with a remaining count and the limit that names it.
    #[must_use]
    pub const fn new(remaining: usize, limit: usize) -> Self {
        Self {
            remaining,
            limit,
            exceeded: None,
        }
    }
}

struct BoundedArraySeed<'a, T> {
    per_array_limit: usize,
    measure: LspBound,
    budget: &'a mut ArrayBudget,
    marker: PhantomData<T>,
}

impl<'de, T> DeserializeSeed<'de> for BoundedArraySeed<'_, T>
where
    T: Deserialize<'de>,
{
    type Value = Option<Vec<T>>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(BoundedArrayVisitor {
            per_array_limit: self.per_array_limit,
            measure: self.measure,
            budget: self.budget,
            marker: self.marker,
        })
    }
}

struct BoundedArrayVisitor<'a, T> {
    per_array_limit: usize,
    measure: LspBound,
    budget: &'a mut ArrayBudget,
    marker: PhantomData<T>,
}

impl<'de, T> Visitor<'de> for BoundedArrayVisitor<'_, T>
where
    T: Deserialize<'de>,
{
    type Value = Option<Vec<T>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("null or a bounded JSON array")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        // The stream never reserves more than the smaller of the two bounds, so
        // a large size hint cannot allocate past the budget.
        let capacity = sequence
            .size_hint()
            .unwrap_or(0)
            .min(self.per_array_limit)
            .min(self.budget.remaining);
        let mut values = Vec::with_capacity(capacity);
        loop {
            let per_array_exhausted = values.len() == self.per_array_limit;
            let total_exhausted = self.budget.remaining == 0;
            if per_array_exhausted || total_exhausted {
                if sequence.next_element::<IgnoredAny>()?.is_some() {
                    self.budget.exceeded = Some(if per_array_exhausted {
                        (self.per_array_limit, self.per_array_limit.saturating_add(1))
                    } else {
                        (self.budget.limit, self.budget.limit.saturating_add(1))
                    });
                    return Err(serde::de::Error::custom(format_args!(
                        "{:?} array bound exceeded",
                        self.measure
                    )));
                }
                return Ok(Some(values));
            }
            self.budget.remaining -= 1;
            match sequence.next_element::<T>()? {
                Some(value) => values.push(value),
                None => {
                    self.budget.remaining += 1;
                    return Ok(Some(values));
                }
            }
        }
    }
}

/// Deserializes one JSON array without allocating past its budget.
///
/// The value may also be JSON `null`, which every optional LSP array result
/// allows. A `null` result becomes an empty list.
///
/// # Errors
///
/// Returns [`LspError::Bounds`] above the per-array limit or the shared budget,
/// and [`LspError::MalformedResponse`] for any other shape.
pub fn deserialize_bounded_array<T>(
    raw: &RawValue,
    per_array_limit: usize,
    measure: LspBound,
    budget: &mut ArrayBudget,
) -> Result<Vec<T>, LspError>
where
    T: for<'de> Deserialize<'de>,
{
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let result = BoundedArraySeed {
        per_array_limit,
        measure,
        budget,
        marker: PhantomData,
    }
    .deserialize(&mut deserializer);
    if let Some((limit, actual)) = budget.exceeded.take() {
        return Err(LspError::Bounds {
            measure,
            limit,
            actual,
        });
    }
    let values = result.map_err(LspError::Json)?;
    deserializer.end().map_err(LspError::Json)?;
    Ok(values.unwrap_or_default())
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
