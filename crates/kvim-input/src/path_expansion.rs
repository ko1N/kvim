//! The expansion of a path that the user typed on the command line.
//!
//! The rules follow Neovim for the forms that name a file: a leading `~`, a
//! variable, `%` for the file of the buffer, and a backslash as the escape. A
//! path that a host passes in a call is no typed text, so nothing expands it.
//! See `docs/input-actions.md`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use thiserror::Error;

/// The characters that a backslash turns into themselves.
const ESCAPED: [char; 6] = [' ', '%', '#', '$', '\\', '~'];

/// The modifiers of `%` that Neovim knows and kvim does not support.
const UNSUPPORTED_MODIFIERS: [char; 8] = ['p', 't', 'r', 'e', 's', 'S', '~', '.'];

/// A typed path that names no file.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum PathExpansionError {
    /// The text holds `%`, and the buffer holds no file.
    #[error("the buffer holds no file name for %")]
    NoFileName,
    /// The text holds a modifier of `%` other than `:h`.
    #[error("% supports no modifier but :h")]
    Modifier,
}

/// Returns the path that the typed text names.
///
/// The `current` value holds the file of the buffer, `home` the home directory,
/// and `variable` answers the value of one environment variable, so the
/// function reads no process state.
///
/// - `~` alone, or before `/`, at the start names the home directory.
/// - `$NAME` and `${NAME}` name the value of a variable. An unset or empty
///   variable stays as it was typed. A value is never expanded again.
/// - `%` names the file of the buffer, and `%:h` the directory above it.
/// - A backslash before a space, `%`, `#`, `$`, `~`, or a backslash names that
///   character. Every other backslash stays.
///
/// # Errors
///
/// Returns [`PathExpansionError`] for `%` without a file, and for another
/// modifier of `%`.
///
/// ```
/// use std::ffi::OsString;
/// use std::path::{Path, PathBuf};
///
/// use kvim_input::expand_path;
///
/// let variable = |name: &str| (name == "OUT").then(|| OsString::from("target"));
/// let current = Some(Path::new("src/main.rs"));
/// let home = Some(Path::new("/home/u"));
/// let expand = |typed| expand_path(typed, current, home, variable);
///
/// assert_eq!(expand("~/a"), Ok(PathBuf::from("/home/u/a")));
/// assert_eq!(expand("$OUT/a"), Ok(PathBuf::from("target/a")));
/// assert_eq!(expand("%:h/b"), Ok(PathBuf::from("src/b")));
/// assert_eq!(expand(r"\$OUT"), Ok(PathBuf::from("$OUT")));
/// ```
pub fn expand_path(
    typed: &str,
    current: Option<&Path>,
    home: Option<&Path>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, PathExpansionError> {
    let value = |name: &str| variable(name).filter(|value| !value.is_empty());
    let mut expanded = OsString::new();
    let mut rest = typed;
    if let Some(after) = rest.strip_prefix('~')
        && (after.is_empty() || after.starts_with('/'))
        && let Some(home) = home
    {
        expanded.push(home);
        rest = after;
    }
    while let Some(next) = rest.chars().next() {
        let after = &rest[next.len_utf8()..];
        rest = match next {
            '\\' => match after.chars().next() {
                Some(escaped) if ESCAPED.contains(&escaped) => {
                    push(&mut expanded, escaped);
                    &after[escaped.len_utf8()..]
                }
                Some(_) | None => {
                    push(&mut expanded, '\\');
                    after
                }
            },
            '%' => {
                let mut file = current.ok_or(PathExpansionError::NoFileName)?;
                let mut after = after;
                while let Some(stripped) = after.strip_prefix(":h") {
                    file = head(file);
                    after = stripped;
                }
                if after
                    .strip_prefix(':')
                    .is_some_and(|modifier| modifier.starts_with(UNSUPPORTED_MODIFIERS))
                {
                    return Err(PathExpansionError::Modifier);
                }
                expanded.push(file);
                after
            }
            '$' => {
                let (name, length) = variable_name(after);
                match value(name).filter(|_| !name.is_empty()) {
                    Some(found) => expanded.push(found),
                    None => {
                        push(&mut expanded, '$');
                        expanded.push(&after[..length]);
                    }
                }
                &after[length..]
            }
            _ => {
                push(&mut expanded, next);
                after
            }
        };
    }
    Ok(PathBuf::from(expanded))
}

/// Writes one path as text that [`expand_path`] reads as that path.
///
/// ```
/// use kvim_input::escape_path;
///
/// assert_eq!(escape_path("a b/100%$x"), r"a b/100\%\$x");
/// assert_eq!(escape_path("~old "), r"\~old\ ");
/// ```
#[must_use]
pub fn escape_path(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for (index, value) in path.char_indices() {
        let last = index + value.len_utf8() == path.len();
        if matches!(value, '\\' | '%' | '#' | '$')
            || (value == '~' && index == 0)
            || (value == ' ' && last)
        {
            escaped.push('\\');
        }
        escaped.push(value);
    }
    escaped
}

fn push(path: &mut OsString, value: char) {
    path.push(OsStr::new(value.encode_utf8(&mut [0; 4])));
}

/// Returns the directory above one path, or `.` for a single name.
fn head(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => path,
    }
}

/// Returns the variable name after a `$`, and the number of bytes that the name
/// and its braces take. A text without a name takes no byte.
fn variable_name(after: &str) -> (&str, usize) {
    let end = |text: &str| {
        text.find(|value: char| !value.is_ascii_alphanumeric() && value != '_')
            .unwrap_or(text.len())
    };
    if let Some(braced) = after.strip_prefix('{') {
        let length = end(braced);
        return if length > 0 && braced[length..].starts_with('}') {
            (&braced[..length], length + 2)
        } else {
            ("", 0)
        };
    }
    let length = end(after);
    (&after[..length], length)
}

#[cfg(test)]
#[path = "path_expansion_tests.rs"]
mod tests;
