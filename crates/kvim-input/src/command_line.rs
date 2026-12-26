//! The command line parser for the fixed first-release command set.
//!
//! kvim implements no Ex grammar. The parser accepts `write`, `write <path>`,
//! `quit`, `qa`, `wq`, `wq <path>`, `x`, `wa`, `wqa`, `xa`, `edit`,
//! `edit <path>`, `recover`, `logs`, `diagnostics`, the `!` variant of `write`,
//! `quit`, `qa`, `wq`, `x`, `wa`, and `edit`, and a line number only. It rejects
//! every other line.
//!
//! A path argument is the complete text after the command name, without the
//! surrounding blanks. A blank inside it belongs to the name of the file. The
//! parser keeps the text as it was typed, and
//! [`expand_path`](crate::expand_path) reads its escapes and its forms.
//!
//! Each command declares one full name and the shortest abbreviation that names
//! it, as Vim does. `quit` declares one character, so `q`, `qu`, `qui`, and
//! `quit` all reach the same command. The declared minimum names the command,
//! and the shortest unique prefix does not: `w` starts both `write` and `wq`,
//! and the minimum of `write` keeps `:w` unambiguous. See
//! `docs/input-actions.md`.

use std::num::NonZeroU32;
use std::path::PathBuf;

use thiserror::Error;

/// The largest command line that kvim accepts, in characters.
///
/// The bound keeps one rejected paste from growing the prompt without limit. A
/// path far below this length still fits every supported filesystem.
pub const COMMAND_LINE_CHARS_MAX: usize = 1024;

/// One accepted command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandLineCommand {
    /// `:w` saves the active buffer.
    Write,
    /// `:w!` saves the active buffer over a changed or a read-only file.
    WriteForce,
    /// `:w <path>` names a buffer without a file, or writes a copy of a buffer
    /// that has one. It refuses a file that exists.
    WriteTo(PathBuf),
    /// `:w! <path>` does the same, and it also replaces a file that exists.
    WriteToForce(PathBuf),
    /// `:q` closes the focused window.
    Quit,
    /// `:q!` closes the focused window and discards unsaved changes.
    QuitDiscard,
    /// `:qa` quits, and refuses while any buffer holds unsaved changes.
    QuitAll,
    /// `:qa!` quits and discards every unsaved change.
    QuitAllDiscard,
    /// `:wq` saves the active buffer, then closes the focused window.
    WriteQuit,
    /// `:wq <path>` writes as `:w <path>`, then closes the focused window.
    WriteQuitTo(PathBuf),
    /// `:wq!` writes as `:w!`, then closes the focused window.
    WriteQuitForce,
    /// `:wq! <path>` writes as `:w! <path>`, then closes the focused window.
    WriteQuitForceTo(PathBuf),
    /// `:x` writes the active buffer when it is modified, then closes the
    /// focused window.
    Exit,
    /// `:x!` does the same, and its write is that of `:w!`.
    ExitForce,
    /// `:wa` writes every modified buffer that holds a file.
    WriteAll,
    /// `:wa!` does the same, and each write is that of `:w!`.
    WriteAllForce,
    /// `:wqa` and `:xa` write as `:wa`, then quit as `:qa`.
    WriteQuitAll,
    /// `:e <path>` opens one file in the focused window.
    Edit(PathBuf),
    /// `:e` reads the file of the focused window again.
    Reload,
    /// `:e!` discards the unsaved changes of that buffer and reads its file.
    ReloadDiscard,
    /// `:rec[over]` asks again about the recovery records of the active file.
    Recover,
    /// `:logs` opens one snapshot of the editor log in a new buffer.
    Log,
    /// `:diagnostics` opens the host report of this machine in a new buffer.
    Diagnostics,
    /// `:<number>` moves the cursor to that line.
    GoToLine(NonZeroU32),
}

/// A rejected command line.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CommandLineError {
    /// The line held no command.
    #[error("the command line is empty")]
    Empty,
    /// The line was longer than [`COMMAND_LINE_CHARS_MAX`].
    #[error("the command line holds {chars} characters, but the maximum is {chars_max}")]
    TooLong {
        /// The number of characters in the rejected line.
        chars: usize,
        /// The accepted maximum.
        chars_max: usize,
    },
    /// The line number was zero, or it did not fit an unsigned 32-bit value.
    #[error("the line number must be between 1 and {max}")]
    LineNumberOutOfRange {
        /// The largest accepted line number.
        max: u32,
    },
    /// The line matched no command name.
    #[error("unknown command: {0}")]
    Unknown(String),
    /// The command is known, and it takes no path.
    #[error(":{0} takes no path")]
    TakesNoPath(String),
    /// The command is known, and it has no `!` variant.
    #[error(":{0} takes no !")]
    TakesNoBang(String),
}

/// The command that one declared name reaches, without its argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NamedCommand {
    /// The name of [`CommandLineCommand::Diagnostics`].
    Diagnostics,
    /// The name of [`CommandLineCommand::Exit`] and
    /// [`CommandLineCommand::ExitForce`].
    Exit,
    /// The name of [`CommandLineCommand::WriteAll`] and
    /// [`CommandLineCommand::WriteAllForce`].
    WriteAll,
    /// The two names of [`CommandLineCommand::WriteQuitAll`].
    WriteQuitAll,
    /// The name of [`CommandLineCommand::Edit`], [`CommandLineCommand::Reload`],
    /// and [`CommandLineCommand::ReloadDiscard`].
    Edit,
    /// The name of [`CommandLineCommand::Log`].
    Log,
    /// The name of [`CommandLineCommand::Quit`] and
    /// [`CommandLineCommand::QuitDiscard`].
    Quit,
    /// The name of [`CommandLineCommand::QuitAll`] and
    /// [`CommandLineCommand::QuitAllDiscard`].
    QuitAll,
    /// The name of [`CommandLineCommand::Recover`].
    Recover,
    /// The name of [`CommandLineCommand::Write`], its `!` variant, and the two
    /// forms with a path.
    Write,
    /// The name of [`CommandLineCommand::WriteQuit`] and
    /// [`CommandLineCommand::WriteQuitTo`].
    WriteQuit,
}

/// The command name of one command line and the path after it.
///
/// The value keeps the name exactly as the user typed it, so a completed line
/// holds the abbreviation that the user chose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandPathArgument<'line> {
    /// The command name, without its separator.
    pub name: &'line str,
    /// The path text after the name, without a surrounding blank.
    pub typed: &'line str,
}

/// Whether a `!` follows the typed name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Bang {
    /// The name carries no `!`.
    Absent,
    /// The name carries a `!`.
    Present,
}

/// One command name and the shortest abbreviation that names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CommandName {
    /// The command that the name reaches.
    command: NamedCommand,
    /// The full name of the command.
    full: &'static str,
    /// The smallest number of leading characters that names the command.
    ///
    /// The value is a promise. A later release may declare a smaller minimum,
    /// because that breaks no command line that already works. A larger one
    /// breaks a command line that a user already types.
    minimum: usize,
}

/// Every declared command name, in ascending order of the full name.
///
/// The table is the sole source of the command names, so one new command needs
/// one new row here and no new completion code. The table holds no `:<number>`
/// row, because a line number is no name. It holds no `<path>` row either,
/// because a path is an argument of a name. See `docs/input-actions.md`.
const NAMES: [CommandName; 12] = [
    CommandName {
        command: NamedCommand::Diagnostics,
        full: "diagnostics",
        minimum: 1,
    },
    CommandName {
        command: NamedCommand::Edit,
        full: "edit",
        minimum: 1,
    },
    CommandName {
        command: NamedCommand::Log,
        full: "logs",
        minimum: 1,
    },
    CommandName {
        command: NamedCommand::QuitAll,
        full: "qa",
        minimum: 2,
    },
    CommandName {
        command: NamedCommand::Quit,
        full: "quit",
        minimum: 1,
    },
    // The minimum of `recover` is that of Neovim, where `:r` is another
    // command.
    CommandName {
        command: NamedCommand::Recover,
        full: "recover",
        minimum: 3,
    },
    CommandName {
        command: NamedCommand::WriteAll,
        full: "wa",
        minimum: 2,
    },
    CommandName {
        command: NamedCommand::WriteQuit,
        full: "wq",
        minimum: 2,
    },
    CommandName {
        command: NamedCommand::WriteQuitAll,
        full: "wqa",
        minimum: 3,
    },
    CommandName {
        command: NamedCommand::Write,
        full: "write",
        minimum: 1,
    },
    CommandName {
        command: NamedCommand::Exit,
        full: "x",
        minimum: 1,
    },
    CommandName {
        command: NamedCommand::WriteQuitAll,
        full: "xa",
        minimum: 2,
    },
];

impl CommandName {
    /// Returns the declared name that `stem` abbreviates.
    ///
    /// The `stem` holds the typed name without its `!`. Every full name holds
    /// ASCII characters only, so a `stem` that starts one holds as many
    /// characters as bytes.
    fn resolve(stem: &str) -> Option<Self> {
        let mut matches = NAMES
            .into_iter()
            .filter(|name| name.full.starts_with(stem) && stem.len() >= name.minimum);
        let resolved = matches.next();
        debug_assert!(
            matches.next().is_none(),
            "the declared minimum of each name resolves one command; see docs/input-actions.md"
        );
        resolved
    }
}

impl CommandLineCommand {
    /// Returns every command name that the text `line` abbreviates, in
    /// ascending order.
    ///
    /// The command-line completion reads this function, so one new row of the
    /// name table serves the parser and the completion together.
    ///
    /// The function offers the full name of a command and never an intermediate
    /// abbreviation, so the list stays short and one cycle shows the whole name.
    /// It offers a name that [`CommandLineCommand::parse`] accepts only, so a
    /// command without a `!` variant never reaches the list with one.
    ///
    /// The function offers a `!` variant only while the text already holds the
    /// `!`. A `!` variant discards unsaved changes and asks nothing, so no cycle
    /// of a text without a `!` writes one.
    ///
    /// ```
    /// use kvim_input::CommandLineCommand;
    ///
    /// // The text holds no `!`, so no `!` variant reaches the list.
    /// assert_eq!(CommandLineCommand::names_matching("q"), ["qa", "quit"]);
    /// // A `!` at the end of the text keeps the `!` variants alone.
    /// assert_eq!(CommandLineCommand::names_matching("q!"), ["qa!", "quit!"]);
    /// // `w` starts four names, and no one of them is a `!` variant.
    /// assert_eq!(CommandLineCommand::names_matching("w"), ["wa", "wq", "wqa", "write"]);
    /// // One new row of the name table serves the parser and the completion.
    /// assert_eq!(CommandLineCommand::names_matching("d"), ["diagnostics"]);
    /// // `wqa` has no `!` variant, and a line number is no name.
    /// assert_eq!(CommandLineCommand::names_matching("w!"), ["wa!", "wq!", "write!"]);
    /// assert!(CommandLineCommand::names_matching("wqa!").is_empty());
    /// assert!(CommandLineCommand::names_matching("42").is_empty());
    /// ```
    pub fn names_matching(line: &str) -> Vec<String> {
        // A separator opens the argument of a command, and an argument is no
        // name. A leading blank names nothing either.
        if line.contains(char::is_whitespace) {
            return Vec::new();
        }
        let (stem, bang) = match line.strip_suffix('!') {
            // A bare `!` names no command.
            Some("") => return Vec::new(),
            Some(stem) => (stem, Bang::Present),
            None => (line, Bang::Absent),
        };
        let mut names = Vec::with_capacity(NAMES.len());
        for name in NAMES {
            if !name.full.starts_with(stem) {
                continue;
            }
            match bang {
                // The typed text holds no `!`, so the plain name is the whole
                // offer. A `!` variant discards unsaved changes and asks
                // nothing, and the user must type that `!` to reach it.
                Bang::Absent => {
                    debug_assert!(
                        Self::parse(name.full).is_ok(),
                        "the parser reads the same name table, so it accepts every full name"
                    );
                    names.push(name.full.to_owned());
                }
                // The typed `!` is a deliberate choice, so the completion
                // serves it. A command without a `!` variant still offers
                // nothing, because the parser rejects that name.
                Bang::Present => {
                    let discarding = format!("{}!", name.full);
                    if Self::parse(&discarding).is_ok() {
                        names.push(discarding);
                    }
                }
            }
        }
        names
    }

    /// Returns the command name of `line` and the path argument after it.
    ///
    /// The first blank ends the name and opens its argument, so a line without
    /// a blank names a command and carries no path. Only `:e[dit]`,
    /// `:w[rite]`, `:w[rite]!`, and `:wq` take a path, so every other name
    /// returns `None`. The rule lives beside the name
    /// table, so the parser and the command-line completion can never disagree
    /// about which command takes a path.
    /// `:wq!` takes a path too.
    ///
    /// ```
    /// use kvim_input::CommandLineCommand;
    ///
    /// let argument = CommandLineCommand::path_argument("e src/ma").expect("`:e` takes a path");
    /// assert_eq!(argument.name, "e");
    /// assert_eq!(argument.typed, "src/ma");
    /// // The name keeps the abbreviation that the user typed.
    /// let full = CommandLineCommand::path_argument("edit ").expect("`:edit` takes a path");
    /// assert_eq!(full.name, "edit");
    /// assert_eq!(full.typed, "");
    /// // A line without a blank is a name, not a path.
    /// assert_eq!(CommandLineCommand::path_argument("edit"), None);
    /// // `:e!` reads the file of the focused window again and takes no path.
    /// assert_eq!(CommandLineCommand::path_argument("e! src"), None);
    /// // The write commands take a path too.
    /// let forced = CommandLineCommand::path_argument("w! out").expect("`:w!` takes a path");
    /// assert_eq!((forced.name, forced.typed), ("w!", "out"));
    /// // No other command takes a path.
    /// assert_eq!(CommandLineCommand::path_argument("q src"), None);
    /// ```
    #[must_use]
    pub fn path_argument(line: &str) -> Option<CommandPathArgument<'_>> {
        let separator = line.find(char::is_whitespace)?;
        let (name, argument) = line.split_at(separator);
        let (stem, bang) = match name.strip_suffix('!') {
            Some(stem) => (stem, Bang::Present),
            None => (name, Bang::Absent),
        };
        // A `!` variant of `edit` reloads the buffer, so it carries no path.
        match (CommandName::resolve(stem)?.command, bang) {
            (NamedCommand::Edit, Bang::Absent)
            | (NamedCommand::Write, Bang::Absent | Bang::Present)
            | (NamedCommand::WriteQuit, Bang::Absent | Bang::Present) => {}
            _ => return None,
        }
        Some(CommandPathArgument {
            name,
            typed: trim_argument(argument),
        })
    }

    /// Parses one command line.
    ///
    /// The `line` holds the text after the `:` prompt character, because `:`
    /// opens the prompt and is not part of the command.
    ///
    /// # Errors
    ///
    /// Returns [`CommandLineError`] for an empty line, a line above
    /// [`COMMAND_LINE_CHARS_MAX`], a line number outside its range, and every
    /// line that matches no accepted command.
    ///
    /// ```
    /// use std::num::NonZeroU32;
    /// use std::path::PathBuf;
    ///
    /// use kvim_input::{CommandLineCommand, CommandLineError};
    ///
    /// assert_eq!(CommandLineCommand::parse("wq"), Ok(CommandLineCommand::WriteQuit));
    /// assert_eq!(
    ///     CommandLineCommand::parse("edit src/main.rs"),
    ///     Ok(CommandLineCommand::Edit(PathBuf::from("src/main.rs")))
    /// );
    /// // Every abbreviation down to the declared minimum names the command.
    /// assert_eq!(CommandLineCommand::parse("quit"), Ok(CommandLineCommand::Quit));
    /// assert_eq!(CommandLineCommand::parse("q"), Ok(CommandLineCommand::Quit));
    /// // `:e` without a path reads the file of the focused window again.
    /// assert_eq!(CommandLineCommand::parse("e"), Ok(CommandLineCommand::Reload));
    /// assert_eq!(CommandLineCommand::parse("edit!"), Ok(CommandLineCommand::ReloadDiscard));
    /// // `:l[ogs]` opens one snapshot of the editor log.
    /// assert_eq!(CommandLineCommand::parse("l"), Ok(CommandLineCommand::Log));
    /// // `:d[iagnostics]` opens the host report of this machine.
    /// assert_eq!(CommandLineCommand::parse("d"), Ok(CommandLineCommand::Diagnostics));
    /// assert_eq!(
    ///     CommandLineCommand::parse("42"),
    ///     Ok(CommandLineCommand::GoToLine(NonZeroU32::new(42).unwrap()))
    /// );
    /// assert_eq!(
    ///     CommandLineCommand::parse("wqall"),
    ///     Err(CommandLineError::Unknown("wqall".to_owned())),
    ///     "the parser accepts a declared abbreviation only"
    /// );
    /// assert_eq!(
    ///     CommandLineCommand::parse("qa out"),
    ///     Err(CommandLineError::TakesNoPath("qa".to_owned()))
    /// );
    /// assert_eq!(
    ///     CommandLineCommand::parse("recover!"),
    ///     Err(CommandLineError::TakesNoBang("recover".to_owned()))
    /// );
    /// ```
    pub fn parse(line: &str) -> Result<Self, CommandLineError> {
        let chars = line.chars().count();
        if chars > COMMAND_LINE_CHARS_MAX {
            return Err(CommandLineError::TooLong {
                chars,
                chars_max: COMMAND_LINE_CHARS_MAX,
            });
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(CommandLineError::Empty);
        }
        // The first separator ends the name and opens the argument. The
        // argument keeps an escaped blank at its end.
        let started = line.trim_start();
        let (word, argument) = match started.find(char::is_whitespace) {
            Some(index) => (&started[..index], trim_argument(&started[index..])),
            None => (started, ""),
        };
        let (stem, bang) = match word.strip_suffix('!') {
            Some(stem) => (stem, Bang::Present),
            None => (word, Bang::Absent),
        };
        let Some(name) = CommandName::resolve(stem) else {
            if !stem.is_empty() && stem.bytes().all(|value| value.is_ascii_digit()) {
                if bang == Bang::Present {
                    return Err(CommandLineError::TakesNoBang(stem.to_owned()));
                }
                if !argument.is_empty() {
                    return Err(CommandLineError::TakesNoPath(word.to_owned()));
                }
                return word
                    .parse::<u32>()
                    .ok()
                    .and_then(NonZeroU32::new)
                    .map(Self::GoToLine)
                    .ok_or(CommandLineError::LineNumberOutOfRange { max: u32::MAX });
            }
            return Err(CommandLineError::Unknown(word.to_owned()));
        };
        let argument = (!argument.is_empty()).then_some(argument);
        // Every combination that no arm names is a rejected line.
        let command = match (name.command, bang, argument) {
            (NamedCommand::Write, Bang::Absent, None) => Self::Write,
            (NamedCommand::Write, Bang::Present, None) => Self::WriteForce,
            (NamedCommand::Write, Bang::Absent, Some(path)) => Self::WriteTo(PathBuf::from(path)),
            (NamedCommand::Write, Bang::Present, Some(path)) => {
                Self::WriteToForce(PathBuf::from(path))
            }
            (NamedCommand::WriteQuit, Bang::Absent, Some(path)) => {
                Self::WriteQuitTo(PathBuf::from(path))
            }
            (NamedCommand::Quit, Bang::Absent, None) => Self::Quit,
            (NamedCommand::Quit, Bang::Present, None) => Self::QuitDiscard,
            (NamedCommand::QuitAll, Bang::Absent, None) => Self::QuitAll,
            (NamedCommand::QuitAll, Bang::Present, None) => Self::QuitAllDiscard,
            (NamedCommand::WriteQuit, Bang::Absent, None) => Self::WriteQuit,
            (NamedCommand::WriteQuit, Bang::Present, None) => Self::WriteQuitForce,
            (NamedCommand::WriteQuit, Bang::Present, Some(path)) => {
                Self::WriteQuitForceTo(PathBuf::from(path))
            }
            (NamedCommand::Exit, Bang::Absent, None) => Self::Exit,
            (NamedCommand::Exit, Bang::Present, None) => Self::ExitForce,
            (NamedCommand::WriteAll, Bang::Absent, None) => Self::WriteAll,
            (NamedCommand::WriteAll, Bang::Present, None) => Self::WriteAllForce,
            (NamedCommand::WriteQuitAll, Bang::Absent, None) => Self::WriteQuitAll,
            // `:e` reads the file of the focused window again, and `:e!` does
            // the same after it discards the unsaved changes of that buffer.
            (NamedCommand::Edit, Bang::Absent, None) => Self::Reload,
            (NamedCommand::Edit, Bang::Present, None) => Self::ReloadDiscard,
            (NamedCommand::Edit, Bang::Absent, Some(path)) => Self::Edit(PathBuf::from(path)),
            (NamedCommand::Recover, Bang::Absent, None) => Self::Recover,
            (NamedCommand::Log, Bang::Absent, None) => Self::Log,
            (NamedCommand::Diagnostics, Bang::Absent, None) => Self::Diagnostics,
            // The name takes a path only where an arm above names one.
            (command, bang, _) => {
                let takes_bang = matches!(
                    command,
                    NamedCommand::Write
                        | NamedCommand::WriteQuit
                        | NamedCommand::WriteAll
                        | NamedCommand::Exit
                        | NamedCommand::Edit
                        | NamedCommand::Quit
                        | NamedCommand::QuitAll
                );
                return Err(if bang == Bang::Present && !takes_bang {
                    CommandLineError::TakesNoBang(stem.to_owned())
                } else {
                    CommandLineError::TakesNoPath(word.to_owned())
                });
            }
        };
        Ok(command)
    }
}

/// Removes the blanks around one argument, and keeps a blank that a backslash
/// escapes at its end.
fn trim_argument(argument: &str) -> &str {
    let argument = argument.trim_start();
    let end = argument.trim_end().len();
    let escapes = argument[..end]
        .bytes()
        .rev()
        .take_while(|&value| value == b'\\')
        .count();
    match argument[end..].chars().next() {
        Some(blank) if escapes % 2 == 1 => &argument[..end + blank.len_utf8()],
        Some(_) | None => &argument[..end],
    }
}

#[cfg(test)]
#[path = "command_line_tests.rs"]
mod tests;
