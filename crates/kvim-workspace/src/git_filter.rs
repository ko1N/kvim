//! The filter drivers that a Git read turns off, and the paths that use one.
//!
//! A filter driver is a program that Git runs to convert the content of a file.
//! The repository can name one in its own configuration, so kvim turns every
//! driver off (D-013). No Git option does that at once, so one read lists the
//! configuration first and then overrides each driver by its name. See
//! `docs/git.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

use kvim_runtime::ProcessRequest;

/// The arguments that list every configured variable of one repository.
///
/// The listing follows every include, and it starts no program.
pub(crate) const LIST_ARGUMENTS: [&str; 3] = ["config", "--list", "-z"];

/// The arguments that name the filter attribute of each path on standard input.
///
/// The read evaluates attributes only, so it starts no filter.
pub(crate) const ATTRIBUTE_ARGUMENTS: [&str; 4] = ["check-attr", "-z", "--stdin", "filter"];

/// The section prefix of every filter variable.
const SECTION: &[u8] = b"filter.";

/// The variable that holds the empty value of one `--config-env` override.
const EMPTY_VARIABLE: &str = "KVIM_GIT_EMPTY";

/// The variable that holds the false value of one `--config-env` override.
const FALSE_VARIABLE: &str = "KVIM_GIT_FALSE";

/// The values that turn one Git Boolean variable off.
const FALSE_VALUES: [&[u8]; 5] = [b"false", b"no", b"off", b"0", b""];

/// The variables of one filter driver that decide what Git does with a file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Driver {
    /// The driver names a `clean` command.
    clean: bool,
    /// The driver names a long-running `process` command.
    process: bool,
    /// Git refuses a read when the conversion of this driver does not run.
    required: bool,
}

impl Driver {
    /// Reports whether Git would convert worktree content before a comparison.
    ///
    /// A `smudge` command alone converts in the other direction, so it changes
    /// no comparison.
    const fn converts(self) -> bool {
        self.clean || self.process || self.required
    }
}

/// Every filter driver that the configuration of one repository names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FilterDrivers(BTreeMap<Vec<u8>, Driver>);

impl FilterDrivers {
    /// Parses the output of [`LIST_ARGUMENTS`].
    ///
    /// Each record holds the variable name, a line break, and the value. A
    /// record without a line break is a Boolean variable that is true. A later
    /// record of one variable replaces an earlier one, as in Git.
    pub(crate) fn parse(listing: &[u8]) -> Self {
        let mut drivers = BTreeMap::<Vec<u8>, Driver>::new();
        for record in listing.split(|byte| *byte == 0) {
            let (key, value) = match record.iter().position(|byte| *byte == b'\n') {
                Some(end) => (&record[..end], Some(&record[end + 1..])),
                None => (record, None),
            };
            let Some(key) = key.strip_prefix(SECTION) else {
                continue;
            };
            // The driver name can hold dots, so the variable follows the last
            // one.
            let Some(dot) = key.iter().rposition(|byte| *byte == b'.') else {
                continue;
            };
            let (name, variable) = (&key[..dot], &key[dot + 1..]);
            let driver = drivers.entry(name.to_vec()).or_default();
            let named = value.is_some_and(|value| !value.is_empty());
            match variable {
                b"clean" => driver.clean = named,
                b"process" => driver.process = named,
                b"required" => {
                    driver.required = value.is_none_or(|value| {
                        !FALSE_VALUES
                            .iter()
                            .any(|off| value.eq_ignore_ascii_case(off))
                    });
                }
                _ => {}
            }
        }
        Self(drivers)
    }

    /// Reports whether one driver converts worktree content.
    pub(crate) fn any_converts(&self) -> bool {
        self.0.values().any(|driver| driver.converts())
    }

    /// Returns the global options and the child variables that turn every
    /// listed driver off.
    ///
    /// Git splits a `-c` argument at its first `=`, so a name that holds one
    /// takes `--config-env` instead, which splits at the last. A Git release
    /// that does not know that option refuses the read, so no such driver runs.
    pub(crate) fn overrides(&self) -> (Vec<OsString>, Vec<(OsString, OsString)>) {
        let mut arguments = Vec::new();
        let mut split_names = false;
        for name in self.0.keys() {
            let splits = name.contains(&b'=');
            split_names |= splits;
            for (variable, off) in [
                ("clean", ""),
                ("smudge", ""),
                ("process", ""),
                ("required", "false"),
            ] {
                let mut key = SECTION.to_vec();
                key.extend_from_slice(name);
                key.push(b'.');
                key.extend_from_slice(variable.as_bytes());
                key.push(b'=');
                if splits {
                    let holder = if off.is_empty() {
                        EMPTY_VARIABLE
                    } else {
                        FALSE_VARIABLE
                    };
                    key.extend_from_slice(holder.as_bytes());
                    let mut argument = OsString::from("--config-env=");
                    argument.push(OsString::from_vec(key));
                    arguments.push(argument);
                } else {
                    key.extend_from_slice(off.as_bytes());
                    arguments.push(OsString::from("-c"));
                    arguments.push(OsString::from_vec(key));
                }
            }
        }
        let variables = if split_names {
            vec![
                (OsString::from(EMPTY_VARIABLE), OsString::new()),
                (OsString::from(FALSE_VARIABLE), OsString::from("false")),
            ]
        } else {
            Vec::new()
        };
        (arguments, variables)
    }

    /// Returns the paths of an [`ATTRIBUTE_ARGUMENTS`] answer whose attribute
    /// names a driver that converts worktree content.
    ///
    /// The answer holds one path, one attribute name, and one value for each
    /// path, all NUL separated. Git writes the same words for a missing
    /// attribute and for a driver with such a name, so a converting driver of
    /// that name takes every such path. That direction claims no clean file.
    pub(crate) fn filtered<'a>(&self, answer: &'a [u8]) -> BTreeSet<&'a OsStr> {
        let mut fields = answer.split(|byte| *byte == 0);
        let mut paths = BTreeSet::new();
        while let (Some(path), Some(_), Some(value)) = (fields.next(), fields.next(), fields.next())
        {
            if self.0.get(value).is_some_and(|driver| driver.converts()) {
                paths.insert(OsStr::from_bytes(path));
            }
        }
        paths
    }
}

/// Writes NUL separated paths to the standard input of one request.
pub(crate) fn write_paths<'a>(
    request: &mut ProcessRequest,
    paths: impl IntoIterator<Item = &'a [u8]>,
) {
    for path in paths {
        request.stdin.extend_from_slice(path);
        request.stdin.push(0);
    }
}

#[cfg(test)]
#[path = "git_filter_tests.rs"]
mod tests;
