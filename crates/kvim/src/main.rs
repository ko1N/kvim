//! The kvim executable entry point.
//!
//! The file keeps argument parsing pure and testable. It performs input and
//! output only after the parser returns one action.
//!
//! The executable is the composition root of the standalone editor. It builds
//! the asynchronous runtime, resolves the worktree root, and hands both to the
//! `editor` module, which owns the terminal for the lifetime of one session.
//! See `docs/architecture.md`.

mod editor;

use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use tokio::runtime;

use clap::Parser;
use kvim_embed::{WorktreeHostReportRequest, WorktreeHostWorkspace};
use kvim_path::{WORKTREE_SYMLINKS_MAX, WorktreeRelativePath, WorktreeRoot};
use kvim_settings::EditorSettings;

use crate::editor::PanicProbe;

/// The environment variable that asks the editor to panic after its first
/// frame.
///
/// The variable proves that the panic hook of the terminal session restores the
/// terminal. Any value enables it, and the editor never prints the value. It is
/// a diagnostic, not an editor feature. See `docs/architecture.md`.
const PANIC_PROBE_VARIABLE: &str = "KVIM_PANIC_PROBE";

/// The reason that the executable cannot start the editor.
///
/// Each variant keeps the failure below it as its source. The command line
/// writes the complete chain through [`describe`].
#[derive(Debug, thiserror::Error)]
enum StartError {
    /// The working directory cannot be read.
    #[error("cannot read the working directory")]
    CurrentDirectory(#[source] io::Error),
    /// The working directory cannot open as a worktree.
    #[error("cannot open the working directory as a worktree")]
    WorkingDirectoryRoot(#[source] kvim_path::WorktreeRootError),
    /// A directory cannot open as a worktree.
    #[error("cannot open {path} as a worktree")]
    Root {
        /// The directory, as shown to the user.
        path: String,
        /// The cause.
        #[source]
        source: kvim_path::WorktreeRootError,
    },
    /// No directory above the argument exists.
    #[error("no directory of {0} exists")]
    NoDirectory(String),
    /// The directory above the argument cannot resolve.
    #[error("cannot resolve {path}")]
    Resolve {
        /// The directory, as shown to the user.
        path: String,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// The argument resolves outside its worktree.
    #[error("{path} lies outside the worktree {root}")]
    Outside {
        /// The argument, as shown to the user.
        path: String,
        /// The worktree root, as shown to the user.
        root: String,
    },
    /// The argument is not a valid worktree path.
    #[error("cannot open {path}")]
    Relative {
        /// The argument, as shown to the user.
        path: String,
        /// The cause.
        #[source]
        source: kvim_path::WorktreeRelativePathError,
    },
    /// The symbolic links of the argument do not end.
    #[error("cannot open {0}: too many levels of symbolic links")]
    SymbolicLinks(String),
    /// The asynchronous runtime cannot start.
    #[error("cannot start the editor runtime")]
    Runtime(#[source] io::Error),
    /// The editor session failed.
    #[error("editor session failed")]
    Editor(#[source] editor::EditorError),
}

/// The command line of the executable.
///
/// The path is a [`PathBuf`], so a file name can hold any bytes. `--` ends the
/// options, so a file name can start with `-`.
#[derive(Debug, Parser)]
#[command(
    name = "kvim",
    version,
    about = "Edit text files in a modal terminal editor.",
    long_about = None
)]
struct Arguments {
    /// Open one file, or one directory
    #[arg(value_name = "PATH")]
    path: Option<PathBuf>,
    /// Print the host report and exit
    #[arg(long, conflicts_with = "path")]
    diagnostics: bool,
}

fn main() -> ExitCode {
    let arguments = match Arguments::try_parse() {
        Ok(arguments) => arguments,
        Err(error) => {
            // Help and version arrive as errors that print to the standard
            // output. A rejected command line ends with the one failure status
            // of this executable.
            let failed = error.use_stderr();
            if error.print().is_err() || failed {
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
    };
    match run(arguments) {
        Ok(editor::Writes::Confirmed) => ExitCode::SUCCESS,
        // The report already names each file, so it needs no second line. The
        // status lets the calling program, such as `git commit`, stop.
        Ok(editor::Writes::Unconfirmed) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("kvim: {}", describe(&error));
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Arguments) -> Result<editor::Writes, StartError> {
    if arguments.diagnostics {
        print!("{}", host_report());
        return Ok(editor::Writes::Confirmed);
    }
    start_editor(arguments.path)
}

/// Starts the editor over one file, or over one empty scratch buffer.
///
/// The function builds the asynchronous runtime that the bounded background
/// services need, because the executable is the composition root. The editor
/// reads the named file through that runtime, never on the event loop. The
/// composition root also resolves the workspace root once, because the language
/// services perform no filesystem lookup.
fn start_editor(path: Option<PathBuf>) -> Result<editor::Writes, StartError> {
    let (root, relative) = editor_start(path.as_deref())?;
    // `plans/001-limit-decisions.md` rows 72 and 78: the Tokio blocking threads
    // are at least the worker permits, stated here from them. Each running
    // worker job holds one blocking thread for one permit. The editor lane and
    // the recovery lane (`parallelism()` permits, as `RuntimeLimits::default`)
    // each hold their share, and the file watcher holds its own.
    let editor_workers = kvim_runtime::RuntimeLimits::default().blocking_threads();
    let recovery_workers = kvim_runtime::parallelism();
    let blocking_threads = editor_workers + recovery_workers + kvim_runtime::WATCH_BLOCKING_THREADS;
    let runtime = runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(blocking_threads)
        .build()
        .map_err(StartError::Runtime)?;
    runtime
        .block_on(async {
            collect_children();
            editor::run(EditorSettings::default(), root, relative, panic_probe()).await
        })
        .map_err(StartError::Editor)
}

/// Makes the system keep the exit status of each child process.
///
/// A program can start kvim with an ignored `SIGCHLD`. The system then drops
/// the status of each child at its exit, so each wait fails with "No child
/// processes", and no formatter, Git read, or language server works. A handler
/// for the signal ends that state. The handler of the runtime stays for the
/// life of the process, also after its listener is dropped. Only the
/// standalone program does this: an embedded editor never changes the signals
/// of its host. See `docs/responsiveness.md`.
///
/// Call it inside the asynchronous runtime, before the first child starts.
#[cfg(unix)]
fn collect_children() {
    use tokio::signal::unix::{SignalKind, signal};

    // A failed registration leaves the state as it was, which is the behavior
    // without this repair.
    drop(signal(SignalKind::child()));
}

/// Only Unix has the signal, and macOS and Linux are the supported platforms.
#[cfg(not(unix))]
fn collect_children() {}

/// Returns the worktree root of one run and the relative path of its argument.
///
/// A run without an argument, and a run whose argument resolves below the
/// working directory, both take that directory as the root. An argument that
/// resolves outside it brings its own root instead, so the editor opens a file
/// that no project of the working directory holds. See `docs/files.md`.
fn editor_start(
    path: Option<&Path>,
) -> Result<(WorktreeRoot, Option<WorktreeRelativePath>), StartError> {
    let current = env::current_dir().map_err(StartError::CurrentDirectory)?;
    let Some(path) = path else {
        return Ok((open_root(&current)?, None));
    };
    let target = follow_links(absolute_argument(&current, path))?;
    // An argument that names one directory selects that directory and opens no
    // file, exactly as a run from inside it does.
    if target.is_dir() {
        return Ok((open_root(&target)?, None));
    }
    let Some(ancestor) = existing_ancestor(&target) else {
        return Err(StartError::NoDirectory(target.display().to_string()));
    };
    let remainder = target.strip_prefix(ancestor).unwrap_or(Path::new(""));
    let anchor = ancestor
        .canonicalize()
        .map_err(|source| StartError::Resolve {
            path: ancestor.display().to_string(),
            source,
        })?;
    let canonical = anchor.join(remainder);

    let inside = current
        .canonicalize()
        .is_ok_and(|current| canonical.starts_with(current));
    let root = if inside {
        open_root(&current)?
    } else {
        open_root(&project_root(&anchor))?
    };
    let Ok(relative) = canonical.strip_prefix(root.as_path()) else {
        return Err(StartError::Outside {
            path: canonical.display().to_string(),
            root: root.as_path().display().to_string(),
        });
    };
    // An argument that names the root itself opens no file, exactly as a run
    // without an argument does.
    if relative.as_os_str().is_empty() {
        return Ok((root, None));
    }
    let relative = WorktreeRelativePath::new(relative).map_err(|source| StartError::Relative {
        path: canonical.display().to_string(),
        source,
    })?;
    Ok((root, Some(relative)))
}

/// Returns the absolute form of one argument, without a `.` or `..` component.
///
/// The function reads no directory, so it resolves no symbolic link. The root
/// selection resolves the links of the directory that it opens.
fn absolute_argument(current: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        current.join(path)
    };
    let mut absolute = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                absolute.pop();
            }
            other => absolute.push(other),
        }
    }
    absolute
}

/// Returns the path that a symbolic link in the last name leads to.
///
/// The root follows from the target, so a link to a file outside the workspace
/// opens that file and shows its real path (D-010). A link to a missing target
/// leads to that path, and the first save creates it, as in Neovim.
fn follow_links(mut path: PathBuf) -> Result<PathBuf, StartError> {
    let argument = path.clone();
    for _ in 0..=WORKTREE_SYMLINKS_MAX {
        let Ok(content) = fs::read_link(&path) else {
            return Ok(path);
        };
        // A relative content resolves from the real directory of the link.
        let base = path.parent().unwrap_or(Path::new("/"));
        let base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
        let next = base.join(content);
        path = match (next.parent().map(Path::canonicalize), next.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => absolute_argument(&base, &next),
        };
    }
    Err(StartError::SymbolicLinks(argument.display().to_string()))
}

/// Returns the deepest existing directory above one absolute path.
///
/// `Path::ancestors` is lexical, so the walk ends after the finitely many
/// components of the path.
fn existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors()
        .skip(1)
        .find(|candidate| candidate.is_dir())
}

/// Returns the project directory that holds one directory.
///
/// The walk takes the first ancestor that holds a `.git` entry, so a file deep
/// inside a repository opens with the whole repository. A `.git` file names a
/// worktree or a submodule, so the walk reads the entry and not its kind. The
/// directory itself is the answer when the walk finds no project.
fn project_root(anchor: &Path) -> PathBuf {
    anchor
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .unwrap_or(anchor)
        .to_path_buf()
}

/// Opens one directory as a worktree root.
fn open_root(path: &Path) -> Result<WorktreeRoot, StartError> {
    WorktreeRoot::open(path).map_err(|source| StartError::Root {
        path: path.display().to_string(),
        source,
    })
}

/// Returns the panic probe that the environment selects.
///
/// The function reads whether the variable exists. It never reads and never
/// reports the value.
fn panic_probe() -> PanicProbe {
    if env::var_os(PANIC_PROBE_VARIABLE).is_some() {
        PanicProbe::AfterFirstFrame
    } else {
        PanicProbe::Disabled
    }
}

/// Returns the workspace root that contains every document of a language server.
///
/// The root is the working directory of the editor, with every symlink
/// resolved. File operations reject every path outside this root. See
/// `docs/language-services.md`.
fn workspace_root() -> Result<WorktreeRoot, StartError> {
    let current = env::current_dir().map_err(StartError::CurrentDirectory)?;
    WorktreeRoot::open(current).map_err(StartError::WorkingDirectoryRoot)
}

/// Returns the host report of this machine as plain text.
///
/// The report names every external program that kvim runs, and whether this
/// host holds it. The internal presentation layer owns the shared builder, and
/// `kvim-embed` publishes this facade-owned wrapper. The `:diagnostics` command
/// of the editor runs the same one, so the flag and the command can never
/// disagree about what the host holds.
///
/// The command line runs before the terminal event loop exists, so it probes
/// the executable search path here. The editor submits the same probe to its
/// bounded worker service instead. See `docs/architecture.md`.
fn host_report() -> String {
    let workspace = match workspace_root() {
        Ok(root) => WorktreeHostWorkspace::Resolved {
            root: root.as_path().to_path_buf(),
        },
        Err(error) => WorktreeHostWorkspace::Unresolved {
            reason: describe(&error),
        },
    };
    WorktreeHostReportRequest::built_in(workspace).run()
}

/// Writes one error and every cause below it.
///
/// The command line is the last boundary, so it shows the complete chain
/// instead of the top-level summary alone.
fn describe(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(source) = cause {
        text.push_str(": ");
        text.push_str(&source.to_string());
        cause = source.source();
    }
    text
}

#[cfg(test)]
mod tests;
