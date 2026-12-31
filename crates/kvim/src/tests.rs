use std::env;
use std::ffi::OsStr;
use std::fs;
use std::future::Future as _;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs as std_fs;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process;
use std::task::{Context, Waker};
use std::thread;
use std::time::Duration;
use tokio::process as tokio_process;
use tokio::runtime;
use tokio::time;

use kvim_embed::{
    SurfaceOwnership, WorktreeBindingMode, WorktreeEditor, WorktreePresentation, WorktreeShutdown,
};
use kvim_terminal::{TerminationSignal, TerminationSource};
use ratatui::layout::Rect;

use crate::editor::{given_up, read_interrupted, standalone_binary_preset, state_directory};

use clap::Parser as _;

use super::{Arguments, StartError, collect_children, editor_start, host_report, project_root};

/// One temporary directory that the tests own and remove.
///
/// The path is canonical, so a comparison against a selected root never fails
/// on a symbolic link of the ambient temporary directory.
struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!(
            "kvim-root-{name}-{}-{:?}",
            process::id(),
            thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("the test creates its own directory");
        Self(path.canonicalize().expect("the new directory resolves"))
    }

    fn directory(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(&path).expect("the test creates its own directory");
        path
    }

    fn file(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the test creates its own directory");
        }
        fs::write(&path, "text\n").expect("the test writes its own file");
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_state_directory_follows_the_xdg_rule() {
    let home = Some(Path::new("/home/reader"));
    let fallback = Some(PathBuf::from("/home/reader/.local/state"));
    let named = state_directory(Some("/state".into()), home);
    assert_eq!(named.directory, Some(PathBuf::from("/state")));
    assert_eq!(named.warning, None);
    for unset in [None, Some("".into())] {
        let selected = state_directory(unset, home);
        assert_eq!(selected.directory, fallback);
        assert_eq!(selected.warning, None);
    }
    let relative = state_directory(Some("state".into()), home);
    assert_eq!(relative.directory, fallback);
    assert!(
        relative.warning.is_some(),
        "the log names the ignored value"
    );
    assert_eq!(state_directory(None, None).directory, None);
}

#[test]
fn a_path_outside_the_working_directory_brings_its_own_root() {
    let outside = TestDirectory::new("outside");
    let file = outside.file("notes.txt");

    let (root, relative) = editor_start(Some(&file)).expect("the argument names one directory");
    assert_eq!(root.as_path(), outside.0);
    assert_eq!(
        relative.expect("the argument names one file").as_path(),
        Path::new("notes.txt")
    );
}

#[test]
fn a_path_outside_the_working_directory_takes_its_enclosing_project() {
    let outside = TestDirectory::new("project");
    outside.directory(".git");
    let file = outside.file("crates/inner/src/main.rs");

    // The walk finds the `.git` entry above the file, so the whole project
    // opens instead of the one directory that holds the file.
    let (root, relative) = editor_start(Some(&file)).expect("the argument names one directory");
    assert_eq!(root.as_path(), outside.0);
    assert_eq!(
        relative.expect("the argument names one file").as_path(),
        Path::new("crates/inner/src/main.rs")
    );
}

#[test]
fn a_missing_directory_inside_the_argument_still_opens_one_buffer() {
    let outside = TestDirectory::new("missing");

    let target = outside.0.join("absent/notes.txt");
    let (root, relative) = editor_start(Some(&target)).expect("the deepest ancestor exists");
    assert_eq!(root.as_path(), outside.0);
    assert_eq!(
        relative.expect("the argument names one file").as_path(),
        Path::new("absent/notes.txt")
    );
}

#[test]
fn a_path_inside_the_working_directory_keeps_that_directory_as_the_root() {
    let current = env::current_dir()
        .and_then(fs::canonicalize)
        .expect("the test process holds a working directory");

    let (root, relative) = editor_start(Some(Path::new("src/main.rs")))
        .expect("the working directory is one worktree");
    assert_eq!(root.as_path(), current);
    assert_eq!(
        relative.expect("the argument names one file").as_path(),
        Path::new("src/main.rs")
    );
}

#[test]
fn parent_components_resolve_before_the_root_selection() {
    let outside = TestDirectory::new("parents");
    outside.file("notes.txt");
    let noisy = outside.0.join("./inner/../notes.txt");

    let (root, relative) = editor_start(Some(&noisy)).expect("the argument names one directory");
    assert_eq!(root.as_path(), outside.0);
    assert_eq!(
        relative.expect("the argument names one file").as_path(),
        Path::new("notes.txt")
    );
}

#[test]
fn an_argument_that_names_the_root_itself_opens_no_file() {
    let outside = TestDirectory::new("itself");

    let (root, relative) =
        editor_start(Some(&outside.0)).expect("the argument names one directory");
    assert_eq!(root.as_path(), outside.0);
    assert!(relative.is_none());
}

#[test]
fn every_file_name_reaches_the_path_argument() {
    let not_utf_8 = OsStr::from_bytes(b"a\xff.txt");
    let cases: [(&[&OsStr], Option<&OsStr>); 4] = [
        (&[], None),
        (&["src/main.rs".as_ref()], Some("src/main.rs".as_ref())),
        (&[not_utf_8], Some(not_utf_8)),
        // `--` ends the options.
        (&["--".as_ref(), "-h".as_ref()], Some("-h".as_ref())),
    ];
    for (line, expected) in cases {
        let arguments = Arguments::try_parse_from([OsStr::new("kvim")].iter().chain(line))
            .unwrap_or_else(|error| panic!("{line:?} is valid: {error}"));
        assert_eq!(
            arguments.path.as_deref(),
            expected.map(Path::new),
            "{line:?}"
        );
        assert!(!arguments.diagnostics);
    }
}

#[test]
fn a_link_in_the_last_name_selects_its_target_and_the_root_of_the_target() {
    let outside = TestDirectory::new("link-outside");
    let inside = TestDirectory::new("link-inside");
    let target = outside.file("secret/notes.txt");
    let missing = outside.0.join("secret/new.txt");
    // A link to a link, and a link whose target does not exist yet.
    std_fs::symlink(&target, inside.0.join("first")).expect("the test links");
    std_fs::symlink("first", inside.0.join("second")).expect("the test links");
    std_fs::symlink(&missing, inside.0.join("dangling")).expect("the test links");

    for (link, expected) in [("second", "notes.txt"), ("dangling", "new.txt")] {
        let (root, relative) =
            editor_start(Some(&inside.0.join(link))).expect("the target has a root");
        assert_eq!(root.as_path(), outside.0.join("secret"), "{link}");
        assert_eq!(
            relative.expect("the link names one file").as_path(),
            Path::new(expected)
        );
    }
}

#[test]
fn a_loop_of_links_ends_with_its_reason() {
    let directory = TestDirectory::new("link-loop");
    std_fs::symlink("b", directory.0.join("a")).expect("the test links");
    std_fs::symlink("a", directory.0.join("b")).expect("the test links");

    let refusal = editor_start(Some(&directory.0.join("a"))).expect_err("a loop names no file");

    assert!(matches!(refusal, StartError::SymbolicLinks(_)), "{refusal}");
}

#[test]
fn the_flag_prints_the_report_of_the_shared_builder() {
    // The flag adds nothing of its own, so one builder answers here and
    // inside the editor. See `docs/architecture.md`.
    let report = host_report();
    assert!(
        report.starts_with("kvim "),
        "the report opens with the version: {report}"
    );
    assert!(report.contains("Language servers ("), "{report}");
    assert!(report.contains("Formatters ("), "{report}");
    assert!(
        !report.contains('\u{1b}'),
        "the report runs outside the alternate screen, so it carries no escape: {report}"
    );
}

#[test]
fn standalone_binary_selects_the_traditional_bindings_and_internal_presentation() {
    let (binding_mode, presentation) = standalone_binary_preset();
    assert_eq!(binding_mode, WorktreeBindingMode::FacadeResolved);
    assert_eq!(presentation, WorktreePresentation::standalone());
    assert_eq!(
        presentation.command_line_ownership(),
        SurfaceOwnership::Embedded
    );
    assert_eq!(
        presentation.statusline_ownership(),
        SurfaceOwnership::Embedded
    );
    assert_eq!(
        presentation.which_key_ownership(),
        SurfaceOwnership::Embedded
    );
    assert_eq!(
        presentation.file_sidebar_ownership(),
        SurfaceOwnership::Embedded
    );
}

#[tokio::test]
async fn facade_lifecycle_runs_inside_the_binary_runtime() {
    let root = env::current_dir().expect("the test process has a working directory");
    let mut editor = WorktreeEditor::builder(root, Rect::new(0, 0, 40, 8))
        .open()
        .expect("the worktree facade opens inside Tokio");
    let _ = editor.dispatch();
    let completed = time::timeout(Duration::from_secs(10), editor.ready())
        .await
        .expect("initial work completes inside the host runtime");
    editor
        .apply(completed, Duration::ZERO)
        .expect("the completion returns to its owner");
    let shutdown = editor.shutdown(Duration::from_secs(10)).await;
    assert!(matches!(shutdown, WorktreeShutdown::Finished { .. }));
}

#[test]
fn a_hangup_never_gives_up_the_last_writes() {
    for ending in [TerminationSignal::Interrupt, TerminationSignal::Terminate] {
        let (requests, mut terminations) = TerminationSource::channel();
        let mut wait = pin!(given_up(&mut terminations));
        let mut context = Context::from_waker(Waker::noop());

        // A closed terminal can send the signal twice.
        for _ in 0..2 {
            requests
                .try_send(TerminationSignal::Hangup)
                .expect("the wait took the signal before");
            assert!(wait.as_mut().poll(&mut context).is_pending());
        }
        requests
            .try_send(ending)
            .expect("the wait took the signal before");

        assert!(wait.as_mut().poll(&mut context).is_ready(), "{ending:?}");
    }
}

/// The variable that turns the inner test below on.
const IGNORED_CHILD_SIGNAL_VARIABLE: &str = "KVIM_TEST_IGNORED_CHILD_SIGNAL";

/// The inner half of the test below. It runs in a process of its own, because
/// the state of a signal belongs to the complete process.
#[test]
fn inner_a_child_reports_its_status_after_the_repair() {
    if env::var_os(IGNORED_CHILD_SIGNAL_VARIABLE).is_none() {
        return;
    }
    let runtime = runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime starts");
    let status = runtime.block_on(async {
        collect_children();
        tokio_process::Command::new("sh")
            .args(["-c", "exit 7"])
            .status()
            .await
    });
    let status = status.expect("the system keeps the status of the child");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn a_start_with_an_ignored_child_signal_still_collects_each_child() {
    // The shell ignores the signal and then becomes this test program, which
    // inherits that state as kvim does from such a parent.
    let program = env::current_exe().expect("the test program has a path");
    let run = process::Command::new("sh")
        .args([
            "-c",
            "trap '' CHLD; exec \"$0\" --exact tests::inner_a_child_reports_its_status_after_the_repair",
        ])
        .arg(&program)
        .env(IGNORED_CHILD_SIGNAL_VARIABLE, "1")
        .output()
        .expect("the shell starts");
    let output = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && output.contains("1 passed"),
        "{output}{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn ctrl_z_asks_for_a_stop_where_neovim_suspends() {
    use kvim_input::{BindingScope, Mode};
    use kvim_terminal::{Key, KeyCode, TerminalEvent};

    use super::editor::asks_for_stop;

    let ctrl_z = TerminalEvent::Key(Key::ctrl(KeyCode::Char('z')));
    for scope in [
        BindingScope::Mode(Mode::Normal),
        BindingScope::Mode(Mode::Visual),
        BindingScope::Mode(Mode::VisualLine),
        BindingScope::Mode(Mode::VisualBlock),
        BindingScope::Sidebar,
    ] {
        assert!(asks_for_stop(&ctrl_z, scope), "{scope} suspends");
    }
    for scope in [
        BindingScope::Mode(Mode::Insert),
        BindingScope::Prompt,
        BindingScope::Picker,
        BindingScope::Confirmation,
    ] {
        assert!(!asks_for_stop(&ctrl_z, scope), "{scope} keeps the key");
    }
    let plain_z = TerminalEvent::Key(Key::plain(KeyCode::Char('z')));
    assert!(!asks_for_stop(&plain_z, BindingScope::Mode(Mode::Normal)));
}

#[test]
fn the_project_walk_reads_every_ancestor_of_a_deep_path() {
    let project = TestDirectory::new("deep-project");
    fs::create_dir(project.0.join(".git")).expect("the temporary directory is writable");
    let mut deep = project.0.clone();
    for _ in 0..100 {
        deep.push("d");
    }
    // The walk is lexical, so the directory below need not exist.
    assert_eq!(project_root(&deep), project.0);
}

#[test]
fn only_an_interrupted_read_repeats() {
    use kvim_terminal::TerminalError;

    let interrupted = TerminalError::Read(ErrorKind::Interrupted.into());
    let broken = TerminalError::Read(ErrorKind::BrokenPipe.into());
    assert!(read_interrupted(&interrupted));
    assert!(!read_interrupted(&broken));
}
