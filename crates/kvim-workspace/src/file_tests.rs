use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use crate::durable::inject_failure;
use crate::temp::{TempDir, bounded, make_fifo};
use kvim_settings::LARGE_FILE_BYTES;

fn load_name(directory: &TempDir, name: &str) -> LoadedFile {
    load(
        &root_of(directory),
        &WorktreeRelativePath::new(name).expect("the name is relative"),
        &FileSettings::default(),
    )
    .expect("the file loads")
}

fn root_of(directory: &TempDir) -> Arc<WorktreeRoot> {
    Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"))
}

fn save_loaded(
    loaded: &LoadedFile,
    content: &str,
    intent: SaveIntent,
) -> DurableOutcome<SavedFile, SaveError> {
    loaded.target.save(
        content,
        loaded.identity,
        intent,
        &FileSettings::default(),
        None,
    )
}

fn set_mode_of(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).expect("the test owns the file");
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("the entry exists")
        .permissions()
        .mode()
        & 0o7777
}

fn text_of(path: &Path) -> String {
    fs::read_to_string(path).expect("the file is readable")
}

/// The names of the directory, in order.
fn names(directory: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&directory.path)
        .expect("the directory exists")
        .map(|entry| {
            entry
                .expect("the entry is readable")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn a_size_reads_in_its_largest_unit_and_rounds_up() {
    let cases = [
        (9, "9 bytes"),
        (1024, "1 KiB"),
        (4 << 20, "4 MiB"),
        ((4 << 20) + 1, "4.1 MiB"),
        (5 << 29, "2.5 GiB"),
    ];
    for (bytes, expected) in cases {
        assert_eq!(size_text(bytes), expected, "{bytes}");
    }
}

#[test]
fn an_oversized_file_reports_both_sizes() {
    let directory = TempDir::new("too-large");
    fs::File::create(directory.join("big"))
        .and_then(|file| file.set_len(21 << 20))
        .expect("the directory is writable");
    let error = load(
        &root_of(&directory),
        &WorktreeRelativePath::new("big").expect("the name is relative"),
        &FileSettings::default(),
    )
    .expect_err("the file is above the bound");
    assert_eq!(
        error.to_string(),
        "21 MiB is more than the 20 MiB that one buffer holds"
    );
}

#[test]
fn a_whole_file_up_to_the_threshold_loads_with_its_progress() {
    let directory = TempDir::new("whole-file");
    // The threshold itself still is a whole file.
    let line = "0123456789abcde\n";
    let text = line.repeat(FileSettings::default().large_file_bytes as usize / line.len());
    directory.write("whole", &text);
    let progress = LoadProgress::default();

    let loaded = load_reporting(
        &root_of(&directory),
        &WorktreeRelativePath::new("whole").expect("the name is relative"),
        &FileSettings::default(),
        &progress,
    )
    .expect("a file at the threshold loads");

    assert_eq!(loaded.text.len() as u64, LARGE_FILE_BYTES);
    assert!(loaded.text == text);
    assert_eq!(progress.percent(), Some(100));
}

#[test]
fn a_staged_file_is_private_before_it_holds_content() {
    let directory = TempDir::new("staging-mode");
    let capability = root_of(&directory)
        .directory()
        .open_dir(".")
        .expect("the root is a directory");
    for mode in [StagingMode::Private, StagingMode::Ordinary] {
        let (_, file, _) = create_staging(&capability, mode).expect("the directory is writable");
        let created = file.metadata().expect("the file is open").mode();
        assert_eq!(created & 0o7777, 0o600, "{mode:?}");
    }
}

#[test]
fn a_save_keeps_the_mode_and_a_new_file_takes_the_mode_of_the_umask() {
    let directory = TempDir::new("save-modes");
    let private = directory.write("private", "old\n");
    set_mode_of(&private, 0o600);
    // The same process creates this file, so it shows what the umask gives.
    let ordinary = directory.write("ordinary", "old\n");

    for name in ["private", "new"] {
        let loaded = load_name(&directory, name);
        save_loaded(&loaded, "new\n", SaveIntent::Checked).expect("the save succeeds");
    }

    assert_eq!(mode_of(&private), 0o600);
    assert_eq!(mode_of(&directory.join("new")), mode_of(&ordinary));
}

#[test]
fn only_a_forced_save_writes_a_read_only_file() {
    let directory = TempDir::new("read-only");
    let path = directory.write("ro", "old\n");
    set_mode_of(&path, 0o444);
    let loaded = load_name(&directory, "ro");

    assert!(matches!(
        save_loaded(&loaded, "new\n", SaveIntent::Checked),
        DurableOutcome::Unchanged(SaveError::ReadOnly)
    ));
    assert_eq!(text_of(&path), "old\n");
    save_loaded(&loaded, "new\n", SaveIntent::Force).expect("a forced save writes");
    assert_eq!(text_of(&path), "new\n");
    assert_eq!(mode_of(&path), 0o444);
}

#[test]
fn a_write_bit_of_another_user_gives_no_write_permission() {
    let directory = TempDir::new("foreign-write-bit");
    let path = directory.write("ro", "old\n");
    set_mode_of(&path, 0o466);
    // A privileged user writes every file, so the case cannot exist for it.
    if fs::OpenOptions::new().append(true).open(&path).is_ok() {
        return;
    }
    let loaded = load_name(&directory, "ro");
    assert!(matches!(
        save_loaded(&loaded, "new\n", SaveIntent::Checked),
        DurableOutcome::Unchanged(SaveError::ReadOnly)
    ));
}

#[test]
fn each_intent_states_which_changed_file_it_writes() {
    for (intent, writes) in [(SaveIntent::Checked, false), (SaveIntent::Force, true)] {
        let directory = TempDir::new("intent-conflict");
        let path = directory.write("a", "old\n");
        let loaded = load_name(&directory, "a");
        fs::write(&path, "from another program\n").expect("the file is writable");

        let outcome = save_loaded(&loaded, "new\n", intent);

        assert_eq!(
            matches!(outcome, DurableOutcome::Committed(_)),
            writes,
            "{intent:?}"
        );
        assert_eq!(
            text_of(&path),
            if writes {
                "new\n"
            } else {
                "from another program\n"
            }
        );
    }
}

#[test]
fn an_approved_state_replaces_that_content_and_no_later_one() {
    let directory = TempDir::new("approved-state");
    let path = directory.write("a", "old\n");
    let mut loaded = load_name(&directory, "a");
    fs::write(&path, "from another program\n").expect("the file is writable");
    let DurableOutcome::Unchanged(SaveError::Conflict { found }) =
        save_loaded(&loaded, "new\n", SaveIntent::Checked)
    else {
        panic!("a changed file is a conflict");
    };
    loaded.identity = Some(found);
    // A second change after the question is another conflict.
    fs::write(&path, "a second change of another program\n").expect("the file is writable");
    let DurableOutcome::Unchanged(SaveError::Conflict { found: second }) =
        save_loaded(&loaded, "new\n", SaveIntent::Checked)
    else {
        panic!("a second change is a conflict again");
    };
    assert_ne!(found, second);
    loaded.identity = Some(second);
    save_loaded(&loaded, "new\n", SaveIntent::Checked).expect("the approved state is replaced");
    assert_eq!(text_of(&path), "new\n");
}

#[test]
fn a_save_keeps_every_hard_link() {
    for mode in [0o644, 0o444] {
        let directory = TempDir::new("hard-link");
        let path = directory.write("a", "old\n");
        let other = directory.join("b");
        fs::hard_link(&path, &other).expect("the directory supports hard links");
        set_mode_of(&path, mode);
        let inode = fs::metadata(&path).expect("the file exists").ino();
        let loaded = load_name(&directory, "a");

        let intent = if mode == 0o444 {
            SaveIntent::Force
        } else {
            SaveIntent::Checked
        };
        save_loaded(&loaded, "new\n", intent).expect("the save succeeds");

        assert_eq!(text_of(&other), "new\n");
        assert_eq!(fs::metadata(&path).expect("the file exists").ino(), inode);
        assert_eq!(mode_of(&path), mode);
        assert_eq!(names(&directory), ["a", "b"], "no backup copy stays");
    }
}

#[test]
fn a_failed_write_in_place_keeps_a_private_backup_of_the_old_text() {
    // A file that holds the usual backup name stays as it is, and a name near
    // the length limit has no room for the suffix.
    let long = "x".repeat(255);
    for (name, occupied) in [("a", false), ("a", true), (long.as_str(), false)] {
        let directory = TempDir::new("partial-in-place");
        let path = directory.write(name, "old\n");
        fs::hard_link(&path, directory.join("b")).expect("the directory supports hard links");
        if occupied {
            directory.write("a~", "of the user\n");
        }
        let loaded = load_name(&directory, name);

        inject_failure(FailurePoint::SaveDirectPartial);
        let DurableOutcome::Indeterminate(report) =
            save_loaded(&loaded, "new\n", SaveIntent::Checked)
        else {
            panic!("a write that stopped part way is indeterminate");
        };

        let SaveError::Partial { backup, .. } = report.primary() else {
            panic!("the report names the backup copy: {report}");
        };
        assert_eq!(text_of(backup), "old\n");
        assert_eq!(mode_of(backup), 0o600);
        assert_eq!(text_of(&path), "n", "the injected point cuts the write");
        if occupied {
            assert_eq!(text_of(&directory.join("a~")), "of the user\n");
        } else if name == "a" {
            assert_eq!(backup.file_name(), Some("a~".as_ref()));
        }
    }
}

/// Makes `closed/a` in a directory that takes no new entry, with a second hard
/// link outside it when `linked`. Returns `None` for a privileged user, which
/// writes every directory.
fn closed_directory(linked: bool) -> Option<(TempDir, PathBuf, LoadedFile)> {
    let directory = TempDir::new("closed-directory");
    let closed = directory.dir("closed");
    let path = closed.join("a");
    fs::write(&path, "old\n").expect("the directory is writable");
    if linked {
        fs::hard_link(&path, directory.join("b")).expect("the directory supports hard links");
    }
    let loaded = load_name(&directory, "closed/a");
    set_mode_of(&closed, 0o555);
    if fs::File::create(closed.join("probe")).is_ok() {
        set_mode_of(&closed, 0o755);
        return None;
    }
    Some((directory, path, loaded))
}

fn save_with_state(
    loaded: &LoadedFile,
    intent: SaveIntent,
    state: Option<&Path>,
) -> DurableOutcome<SavedFile, SaveError> {
    let files = FileSettings::default();
    loaded
        .target
        .save("new\n", loaded.identity, intent, &files, state)
}

#[test]
fn a_directory_that_takes_no_file_is_saved_in_place_with_a_copy_in_the_state_directory() {
    for linked in [false, true] {
        let Some((directory, path, loaded)) = closed_directory(linked) else {
            return;
        };
        let inode = fs::metadata(&path).expect("the file exists").ino();
        let state = directory.join("state");

        let saved = save_with_state(&loaded, SaveIntent::Checked, Some(&state));
        set_mode_of(&directory.join("closed"), 0o755);

        assert!(matches!(saved, DurableOutcome::Committed(_)), "{linked}");
        assert_eq!(text_of(&path), "new\n");
        assert_eq!(fs::metadata(&path).expect("the file exists").ino(), inode);
        let backups = state.join("kvim/backup");
        assert_eq!(mode_of(&backups), 0o700);
        assert_eq!(
            fs::read_dir(&backups)
                .expect("the directory exists")
                .count(),
            0,
            "no copy stays after a save"
        );
    }
}

#[test]
fn without_a_state_directory_only_a_forced_save_writes_into_a_closed_directory() {
    for linked in [false, true] {
        let Some((directory, path, loaded)) = closed_directory(linked) else {
            return;
        };

        let checked = save_with_state(&loaded, SaveIntent::Checked, None);
        let kept = text_of(&path);
        let forced = save_with_state(&loaded, SaveIntent::Force, None);
        set_mode_of(&directory.join("closed"), 0o755);

        assert!(matches!(
            checked,
            DurableOutcome::Unchanged(SaveError::Backup(_))
        ));
        assert_eq!(kept, "old\n");
        assert!(matches!(forced, DurableOutcome::Committed(_)));
        assert_eq!(text_of(&path), "new\n");
    }
}

#[test]
fn a_failed_write_keeps_the_copy_in_the_state_directory_and_replaces_no_other_copy() {
    let Some((directory, path, loaded)) = closed_directory(false) else {
        return;
    };
    let state = directory.join("state");
    let hash = content_hash(loaded.target.as_path().as_os_str().as_encoded_bytes());

    // The second failure meets the copy that the first one left.
    let mut kept = Vec::new();
    for name in [format!("{hash:016x}~"), format!("{hash:016x}-2~")] {
        fs::write(&path, "old\n").expect("the file is writable");
        let loaded = load_name(&directory, "closed/a");
        inject_failure(FailurePoint::SaveDirectPartial);
        let DurableOutcome::Indeterminate(report) =
            save_with_state(&loaded, SaveIntent::Checked, Some(&state))
        else {
            panic!("a write that stopped part way is indeterminate");
        };
        let SaveError::Partial { backup, .. } = report.primary() else {
            panic!("the report names the backup copy: {report}");
        };
        assert_eq!(*backup, state.join("kvim/backup").join(name));
        assert_eq!(mode_of(backup), 0o600);
        kept.push(backup.clone());
    }
    set_mode_of(&directory.join("closed"), 0o755);

    for backup in kept {
        assert_eq!(text_of(&backup), "old\n");
    }
}

#[test]
fn a_refused_mode_change_stops_only_a_save_that_would_lose_the_mode() {
    for (name, mode, saves) in [
        ("private", Some(0o600), true),
        ("new", None, true),
        ("wider", Some(0o644), false),
    ] {
        let directory = TempDir::new("refused-mode");
        let path = directory.join(name);
        if let Some(mode) = mode {
            directory.write(name, "old\n");
            set_mode_of(&path, mode);
        }
        let loaded = load_name(&directory, name);

        inject_failure(FailurePoint::ModeChange);
        let saved = save_loaded(&loaded, "new\n", SaveIntent::Checked);

        assert_eq!(
            matches!(saved, DurableOutcome::Committed(_)),
            saves,
            "{name}"
        );
        assert_eq!(text_of(&path), if saves { "new\n" } else { "old\n" });
        assert_eq!(names(&directory), [name], "no temporary file stays");
    }
}

#[test]
fn a_name_near_the_length_limit_saves() {
    let directory = TempDir::new("long-name");
    let name = "y".repeat(255);
    let path = directory.write(&name, "old\n");
    let loaded = load_name(&directory, &name);

    save_loaded(&loaded, "new\n", SaveIntent::Checked).expect("the save succeeds");

    assert_eq!(text_of(&path), "new\n");
}

#[test]
fn a_named_pipe_blocks_neither_a_load_nor_a_save() {
    for atomic_save in [true, false] {
        let directory = TempDir::new("pipe-load-save");
        let path = directory.write("a", "old\n");
        let loaded = load_name(&directory, "a");
        fs::remove_file(&path).expect("the file exists");
        make_fifo(&path);

        let root = root_of(&directory);
        let target = loaded.target.clone();
        let (opened, saved) = bounded(move || {
            let files = FileSettings {
                atomic_save,
                ..FileSettings::default()
            };
            let name = WorktreeRelativePath::new("a").expect("the name is relative");
            (
                load(&root, &name, &files).map(drop),
                target.save("new\n", None, SaveIntent::Force, &files, None),
            )
        });

        assert!(matches!(opened, Err(OpenError::UnsupportedKind)));
        assert!(matches!(
            saved,
            DurableOutcome::Unchanged(SaveError::UnsupportedKind)
        ));
    }
}

#[test]
fn a_save_through_a_link_stays_possible_and_keeps_the_link() {
    let directory = TempDir::new("save-link");
    let path = directory.write("a", "old\n");
    symlink("a", directory.join("link")).expect("the directory supports links");
    let loaded = load_name(&directory, "link");

    save_loaded(&loaded, "new\n", SaveIntent::Checked).expect("the save succeeds");

    assert_eq!(text_of(&path), "new\n");
    assert!(
        fs::symlink_metadata(directory.join("link"))
            .expect("the link stays")
            .is_symlink()
    );
}
