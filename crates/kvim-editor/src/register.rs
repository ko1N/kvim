//! The registers and the shape that a paste follows.
//!
//! The `editor` module owns every register value. The `clipboard` module mirrors
//! the unnamed register into the system clipboard, and it never sees a named
//! register. A clipboard failure never removes the value that this module
//! holds. See `docs/clipboard.md`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error;
use std::fmt;
use std::mem;
use std::sync::Arc;

use kvim_core::{COPIED_TEXT_BYTES_MAX, LineEnding};

/// The largest text that one register holds, in bytes.
///
/// The value is [`COPIED_TEXT_BYTES_MAX`], so a yank of a complete buffer fits.
/// A repeat or an append that would pass it is refused, and the editor reports
/// the refusal.
///
/// Anchor: equal to `COPIED_TEXT_BYTES_MAX`, the threshold of 20 MiB (D-046).
pub const REGISTER_BYTES_MAX: usize = COPIED_TEXT_BYTES_MAX;

/// The largest number of named registers that one session holds.
///
/// The accepted names are the 26 ASCII letters and the 10 ASCII digits. The
/// `input` charter validates every name before it reaches this module, and an
/// upper-case name appends to its lower-case register, so it opens no further
/// entry. The map therefore cannot pass this bound.
///
/// Anchor: structure, 26 letters and 10 digits (D-022).
pub const NAMED_REGISTERS_MAX: usize = 36;

/// The shape that a paste of one register value follows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegisterShape {
    /// A run of characters. A paste puts the text beside the cursor.
    Characterwise,
    /// Complete lines. The text ends with one line ending.
    Linewise,
    /// A rectangle of columns. One register line belongs to one buffer line.
    Blockwise,
}

/// A public register value did not establish its size or shape invariant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegisterValueError {
    /// The text exceeds [`REGISTER_BYTES_MAX`].
    TooLarge {
        /// The supplied byte count.
        bytes: usize,
    },
    /// A linewise value does not end with the selected line ending.
    MalformedLinewise,
}

impl fmt::Display for RegisterValueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes } => write!(
                formatter,
                "the register value holds {bytes} bytes, above the {REGISTER_BYTES_MAX}-byte limit"
            ),
            Self::MalformedLinewise => {
                formatter.write_str("a linewise register value must end with a line ending")
            }
        }
    }
}

impl error::Error for RegisterValueError {}

/// One register value: the stored text and the shape that a paste follows.
///
/// The text ends each line with a line feed alone, for every buffer and for
/// the clipboard. A paste gives the lines the line ending of its buffer.
///
/// # Examples
///
/// ```
/// use kvim_editor::{RegisterShape, RegisterValue};
///
/// let value = RegisterValue::linewise("one").expect("the value is bounded");
/// assert_eq!(value.shape(), RegisterShape::Linewise);
/// // A linewise value always ends with one line ending.
/// assert_eq!(value.text(), "one\n");
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisterValue {
    /// The text is shared, so a copy of the registers costs no text memory.
    text: Arc<str>,
    shape: RegisterShape,
    /// Whether the value stands for a text above [`REGISTER_BYTES_MAX`]. A
    /// register never stores such a value.
    oversized: bool,
}

impl RegisterValue {
    /// Creates a value with an explicit shape.
    ///
    /// A linewise text must already end with one line ending. Prefer
    /// [`RegisterValue::linewise`], which appends a missing line ending.
    /// # Errors
    ///
    /// Returns [`RegisterValueError::TooLarge`] when `text` exceeds the
    /// register byte limit. Returns [`RegisterValueError::MalformedLinewise`]
    /// when explicit linewise text has no line ending.
    pub fn new(text: impl Into<String>, shape: RegisterShape) -> Result<Self, RegisterValueError> {
        let mut text = text.into();
        if let Cow::Owned(normalized) = LineEnding::with_line_feeds(&text) {
            text = normalized;
        }
        if text.len() > REGISTER_BYTES_MAX {
            return Err(RegisterValueError::TooLarge { bytes: text.len() });
        }
        if shape == RegisterShape::Linewise && !text.ends_with('\n') {
            return Err(RegisterValueError::MalformedLinewise);
        }
        Ok(Self {
            text: text.into(),
            shape,
            oversized: false,
        })
    }

    fn from_validated(text: String, shape: RegisterShape) -> Self {
        debug_assert!(
            text.len() <= REGISTER_BYTES_MAX,
            "the caller checked the register byte limit"
        );
        debug_assert!(
            shape != RegisterShape::Linewise || text.ends_with('\n'),
            "the caller normalized linewise register text"
        );
        Self {
            text: text.into(),
            shape,
            oversized: false,
        }
    }

    /// Creates a characterwise value.
    ///
    /// # Errors
    ///
    /// Returns [`RegisterValueError::TooLarge`] when `text` exceeds the limit.
    pub fn characterwise(text: impl Into<String>) -> Result<Self, RegisterValueError> {
        Self::new(text, RegisterShape::Characterwise)
    }

    /// Creates a linewise value and appends a missing line ending.
    ///
    /// # Errors
    ///
    /// Returns [`RegisterValueError::TooLarge`] when the normalized text
    /// exceeds the limit.
    pub fn linewise(text: impl Into<String>) -> Result<Self, RegisterValueError> {
        let mut text = text.into();
        if !text.ends_with('\n') {
            if text.len() >= REGISTER_BYTES_MAX {
                return Err(RegisterValueError::TooLarge {
                    bytes: text.len().saturating_add(1),
                });
            }
            text.push('\n');
        }
        Self::new(text, RegisterShape::Linewise)
    }

    /// Creates a blockwise value from one text for each selected line.
    ///
    /// A line that the block does not reach contributes an empty text, so the
    /// rectangle keeps one register line for each selected buffer line.
    ///
    /// # Errors
    ///
    /// Returns [`RegisterValueError::TooLarge`] when the joined text exceeds
    /// the limit.
    pub fn blockwise(lines: &[String]) -> Result<Self, RegisterValueError> {
        Self::new(lines.join("\n"), RegisterShape::Blockwise)
    }

    /// Returns the mark of a text that is larger than a register holds.
    ///
    /// A command over such a text still changes the buffer. A write of the
    /// mark keeps the register, and [`Registers::take_skipped`] reports it.
    pub(crate) fn oversized() -> Self {
        Self {
            text: Arc::from(""),
            shape: RegisterShape::Characterwise,
            oversized: true,
        }
    }

    /// Returns the stored text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the shape that a paste follows.
    #[must_use]
    pub const fn shape(&self) -> RegisterShape {
        self.shape
    }

    /// Reports whether the value holds no text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Returns one text for each line of a blockwise value.
    #[must_use]
    pub fn block_lines(&self) -> Vec<&str> {
        self.text.split('\n').collect()
    }

    /// Repeats the value, as a count before a paste command requests.
    ///
    /// A characterwise or linewise value repeats its complete text. A blockwise
    /// value repeats each block line, because the rectangle grows sideways. The
    /// value stays unchanged when the repeated text would pass
    /// [`REGISTER_BYTES_MAX`].
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_editor::RegisterValue;
    ///
    /// let value = RegisterValue::characterwise("ab")
    ///     .expect("the value is bounded")
    ///     .repeated(3);
    /// assert_eq!(value.text(), "ababab");
    /// ```
    #[must_use]
    pub fn repeated(&self, times: usize) -> Self {
        if times <= 1 || self.text.len().saturating_mul(times) > REGISTER_BYTES_MAX {
            return self.clone();
        }
        let text = match self.shape {
            RegisterShape::Characterwise | RegisterShape::Linewise => self.text.repeat(times),
            RegisterShape::Blockwise => self
                .block_lines()
                .iter()
                .map(|line| line.repeat(times))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        Self::from_validated(text, self.shape)
    }

    /// Returns this value with `other` appended to it.
    ///
    /// An upper-case register name appends, which is the rule that Vim follows.
    /// The result keeps the shape of this value, and a linewise result keeps its
    /// final line ending, so a later paste still opens whole lines. The value
    /// stays unchanged when the joined text would pass [`REGISTER_BYTES_MAX`].
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_editor::RegisterValue;
    ///
    /// let first = RegisterValue::linewise("one")
    ///     .expect("the value is bounded");
    /// let second = RegisterValue::linewise("two")
    ///     .expect("the value is bounded");
    /// let joined = first.appended(&second);
    /// assert_eq!(joined.text(), "one\ntwo\n");
    /// ```
    #[must_use]
    pub fn appended(&self, other: &Self) -> Self {
        if self.text.len().saturating_add(other.text.len()) > REGISTER_BYTES_MAX {
            return self.clone();
        }
        let mut text = String::from(&*self.text);
        text.push_str(&other.text);
        match self.shape {
            RegisterShape::Linewise => Self::linewise(text).unwrap_or_else(|_| self.clone()),
            RegisterShape::Characterwise | RegisterShape::Blockwise => {
                Self::from_validated(text, self.shape)
            }
        }
    }
}

/// The register that one operation writes to or reads from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegisterTarget {
    /// The unnamed register, which the system clipboard mirrors.
    Unnamed,
    /// One named register, which the system clipboard never sees.
    Named(char),
    /// One named register that a write appends to.
    Append(char),
    /// The black-hole register: a write discards, and a read holds nothing.
    BlackHole,
}

impl RegisterTarget {
    /// Returns the target that one resolved register name selects.
    ///
    /// `None` and `"` both name the unnamed register, because an operation
    /// without a name and an operation that names `"` reach the same place.
    fn of(register: Option<char>) -> Self {
        match register {
            None | Some('"') => Self::Unnamed,
            Some('_') => Self::BlackHole,
            Some(name) if name.is_ascii_uppercase() => Self::Append(name.to_ascii_lowercase()),
            Some(name) if name.is_ascii_alphanumeric() => Self::Named(name),
            // The input charter validates every name before it arrives here.
            Some(_) => Self::Unnamed,
        }
    }
}

/// The registers that one editor session holds.
///
/// The unnamed register answers every operation that names no register. A named
/// register answers one operation that names it, and the system clipboard never
/// sees it, because [`Registers::revision`] counts the unnamed writes alone. See
/// `docs/clipboard.md`.
///
/// # Examples
///
/// ```
/// use kvim_editor::{RegisterValue, Registers};
///
/// let mut registers = Registers::default();
/// assert!(registers.unnamed().is_none());
///
/// registers.set_unnamed(
///     RegisterValue::characterwise("alpha").expect("the value is bounded"),
/// );
/// assert_eq!(registers.unnamed().map(RegisterValue::text), Some("alpha"));
/// assert_eq!(registers.revision(), 1);
///
/// // A named write leaves the unnamed register and the revision unchanged.
/// registers.write(
///     Some('a'),
///     RegisterValue::characterwise("beta").expect("the value is bounded"),
/// );
/// assert_eq!(registers.value(Some('a')).map(RegisterValue::text), Some("beta"));
/// assert_eq!(registers.revision(), 1);
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Registers {
    unnamed: Option<RegisterValue>,
    named: BTreeMap<char, RegisterValue>,
    revision: u64,
    /// Whether a command met a text that is larger than a register holds.
    skipped: bool,
}

impl Registers {
    /// Returns the unnamed register value.
    #[must_use]
    pub const fn unnamed(&self) -> Option<&RegisterValue> {
        self.unnamed.as_ref()
    }

    /// Writes the unnamed register value.
    pub fn set_unnamed(&mut self, value: RegisterValue) {
        self.unnamed = Some(value);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Returns the value that one resolved register name holds.
    ///
    /// `None` and `"` both read the unnamed register. `_` is the black-hole
    /// register and holds nothing. An upper-case name reads its lower-case
    /// register, because the two names write one value.
    #[must_use]
    pub fn value(&self, register: Option<char>) -> Option<&RegisterValue> {
        match RegisterTarget::of(register) {
            RegisterTarget::Unnamed => self.unnamed(),
            RegisterTarget::Named(name) | RegisterTarget::Append(name) => self.named.get(&name),
            RegisterTarget::BlackHole => None,
        }
    }

    /// Reports whether [`Registers::write`] can keep the complete value.
    ///
    /// Only an append can pass the bound, because every value holds at most
    /// [`REGISTER_BYTES_MAX`] bytes. A linewise result can gain one line
    /// ending.
    pub(super) fn accepts(&self, register: Option<char>, value: &RegisterValue) -> bool {
        let RegisterTarget::Append(name) = RegisterTarget::of(register) else {
            return true;
        };
        self.named.get(&name).is_none_or(|stored| {
            let joined = stored.text.len().saturating_add(value.text.len());
            let ending =
                usize::from(stored.shape == RegisterShape::Linewise && !value.text.ends_with('\n'));
            joined.saturating_add(ending) <= REGISTER_BYTES_MAX
        })
    }

    /// Reports once whether a command met a text above the register limit.
    ///
    /// Such a command changes the text and fills no register
    /// (`docs/large-files.md`). The owner shows a message for it.
    pub fn take_skipped(&mut self) -> bool {
        mem::take(&mut self.skipped)
    }

    /// Writes the value that one resolved register name selects.
    ///
    /// A write to `_` discards the value, which is what the black-hole register
    /// means. An upper-case name appends to its lower-case register. Every other
    /// name replaces the stored value.
    ///
    pub fn write(&mut self, register: Option<char>, value: RegisterValue) {
        if value.oversized {
            self.skipped = true;
            return;
        }
        match RegisterTarget::of(register) {
            RegisterTarget::Unnamed => self.set_unnamed(value),
            RegisterTarget::Named(name) => {
                self.named.insert(name, value);
            }
            RegisterTarget::Append(name) => {
                let joined = match self.named.get(&name) {
                    Some(stored) => stored.appended(&value),
                    None => value,
                };
                self.named.insert(name, joined);
            }
            RegisterTarget::BlackHole => {}
        }
        debug_assert!(
            self.named.len() <= NAMED_REGISTERS_MAX,
            "the accepted names bound the map"
        );
    }

    /// Returns the number of writes that the unnamed register received.
    ///
    /// A named write never changes this count, so the system clipboard mirror
    /// sees the unnamed register alone.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(test)]
#[path = "register_tests.rs"]
mod tests;
