use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;

use super::*;
use crate::temp::{TempDir, bounded, make_fifo};

fn relative(path: &str) -> WorktreeRelativePath {
    WorktreeRelativePath::new(path).expect("the path is relative")
}

fn root_of(directory: &TempDir) -> Arc<WorktreeRoot> {
    Arc::new(WorktreeRoot::open(&directory.path).expect("the worktree exists"))
}

fn run(
    directory: &TempDir,
    operation: FileOperation,
) -> Result<DurableOutcome<MutationOutcome, MutationError>, MutationError> {
    MutationPlan::stage(&operation, &root_of(directory), &[]).map(MutationPlan::apply)
}

fn rename(from: &str, to: &str) -> FileOperation {
    FileOperation::Rename {
        from: relative(from),
        to: relative(to),
    }
}

fn copy_into(source: &str, destination: &str) -> FileOperation {
    FileOperation::Transfer {
        mode: TransferMode::Copy,
        sources: vec![relative(source)],
        destination: WorktreeDirectoryPath::Relative(relative(destination)),
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("the entry exists")
        .permissions()
        .mode()
        & 0o7777
}

#[test]
fn a_delete_and_a_move_act_on_the_link_itself() {
    let outside = TempDir::new("link-targets");
    let target = outside.write("kept", "kept\n");
    for link_target in [Path::new("no-such-entry"), target.as_path()] {
        for operation in [
            FileOperation::Delete {
                paths: vec![relative("link")],
            },
            rename("link", "moved"),
            FileOperation::Transfer {
                mode: TransferMode::Move,
                sources: vec![relative("link")],
                destination: WorktreeDirectoryPath::Relative(relative("sub")),
            },
        ] {
            let directory = TempDir::new("link-mutation");
            directory.dir("sub");
            symlink(link_target, directory.join("link")).expect("links are supported");

            let outcome = run(&directory, operation.clone()).expect("the link stages");

            assert!(
                matches!(outcome, DurableOutcome::Committed(_)),
                "{operation:?}"
            );
            assert!(!is_link(&directory.join("link")), "{operation:?}");
            for moved in ["moved", "sub/link"] {
                if is_link(&directory.join(moved)) {
                    assert_eq!(
                        fs::read_link(directory.join(moved)).expect("the link is readable"),
                        link_target
                    );
                }
            }
            assert_eq!(
                fs::read_to_string(&target).expect("the target stays"),
                "kept\n"
            );
        }
    }
}

#[test]
fn a_link_above_the_entry_cannot_move_a_mutation_out_of_the_root() {
    let outside = TempDir::new("link-above-outside");
    let target = outside.write("kept", "kept\n");
    let directory = TempDir::new("link-above");
    symlink(&outside.path, directory.join("away")).expect("links are supported");
    directory.write("a", "a\n");

    for operation in [
        FileOperation::Delete {
            paths: vec![relative("away/kept")],
        },
        rename("away/kept", "taken"),
        rename("a", "away/a"),
    ] {
        let refused = run(&directory, operation.clone()).map(drop);
        assert!(
            matches!(refused, Err(MutationError::Confinement { .. })),
            "{operation:?}: {refused:?}"
        );
    }
    assert!(target.exists());
}

#[test]
fn a_dangling_link_at_a_destination_counts_as_an_entry() {
    let directory = TempDir::new("link-destination");
    directory.write("a", "a\n");
    symlink("no-such-entry", directory.join("b")).expect("links are supported");

    assert!(matches!(
        run(&directory, rename("a", "b")),
        Err(MutationError::Collision { .. })
    ));
}

#[test]
fn a_name_near_the_length_limit_is_renamed_and_deleted() {
    let directory = TempDir::new("long-mutation");
    let long = "n".repeat(255);
    let other = "m".repeat(255);
    directory.write(&long, "text\n");

    for operation in [
        rename(&long, &other),
        FileOperation::Delete {
            paths: vec![relative(&other)],
        },
    ] {
        let outcome = run(&directory, operation).expect("the entry stages");
        assert!(matches!(outcome, DurableOutcome::Committed(_)));
    }
    assert_eq!(
        fs::read_dir(&directory.path)
            .expect("the root exists")
            .count(),
        0
    );
}

#[test]
fn a_copy_keeps_private_modes() {
    let directory = TempDir::new("copy-modes");
    let private = directory.dir("private");
    let file = private.join("file");
    fs::write(&file, "secret\n").expect("the directory is writable");
    fs::set_permissions(&file, Permissions::from_mode(0o600)).expect("the test owns it");
    fs::set_permissions(&private, Permissions::from_mode(0o700)).expect("the test owns it");
    let shared = directory.dir("private/shared");
    fs::set_permissions(&shared, Permissions::from_mode(0o750)).expect("the test owns it");
    directory.dir("into");

    run(&directory, copy_into("private", "into"))
        .expect("the directory stages")
        .expect("the copy succeeds");

    assert_eq!(mode_of(&directory.join("into/private")), 0o700);
    assert_eq!(mode_of(&directory.join("into/private/shared")), 0o750);
    assert_eq!(mode_of(&directory.join("into/private/file")), 0o600);
}

#[test]
fn a_refused_copy_changes_nothing_and_says_so() {
    let directory = TempDir::new("copy-refused");
    let source = directory.dir("source");
    make_fifo(&source.join("pipe"));
    make_fifo(&directory.join("alone"));
    let unreadable = directory.write("unreadable", "secret\n");
    fs::set_permissions(&unreadable, Permissions::from_mode(0o000)).expect("the test owns it");
    directory.dir("into");

    for name in ["alone", "source", "unreadable"] {
        let root = root_of(&directory);
        let operation = copy_into(name, "into");
        let outcome = bounded(move || {
            MutationPlan::stage(&operation, &root, &[])
                .expect("the entry stages")
                .apply()
        });
        assert!(
            matches!(outcome, DurableOutcome::Unchanged(_)),
            "{name}: {outcome:?}"
        );
    }
    assert_eq!(
        fs::read_dir(directory.join("into"))
            .expect("the directory exists")
            .count(),
        0
    );
}

/// The unsaved changes of `real/a`, which `linked` reaches too and which the
/// link `link` points to.
fn dirty_buffer() -> OpenBuffer {
    OpenBuffer {
        id: BufferId::new(1),
        path: relative("real/a"),
        is_modified: true,
        is_missing: false,
    }
}

fn linked_directory() -> TempDir {
    let directory = TempDir::new("linked-buffer");
    directory.dir("real");
    directory.dir("other");
    directory.write("real/a", "disk\n");
    directory.write("other/a", "other\n");
    symlink("real", directory.join("linked")).expect("links are supported");
    symlink("real/a", directory.join("link")).expect("links are supported");
    directory
}

#[test]
fn a_path_through_a_link_meets_the_unsaved_changes_of_the_entry() {
    let directory = linked_directory();
    let root = root_of(&directory);
    let buffers = [dirty_buffer()];
    for operation in [
        FileOperation::Delete {
            paths: vec![relative("linked/a")],
        },
        // The destination loses its entry.
        FileOperation::Transfer {
            mode: TransferMode::Copy,
            sources: vec![relative("other/a")],
            destination: WorktreeDirectoryPath::Relative(relative("linked")),
        },
    ] {
        let staged = MutationPlan::stage(&operation, &root, &buffers);

        assert!(
            matches!(staged, Err(MutationError::DirtyBuffer { .. })),
            "{operation:?}: {staged:?}"
        );
    }

    let moved = MutationPlan::stage(&rename("linked/a", "linked/b"), &root, &buffers)
        .expect("a move keeps the changes");

    assert_eq!(
        moved.updates(),
        [BufferPathUpdate {
            buffer: BufferId::new(1),
            path: root.as_path().join("real/b"),
        }]
    );
}

#[test]
fn a_mutation_of_a_link_leaves_the_changes_of_its_target_alone() {
    let directory = linked_directory();
    let root = root_of(&directory);
    let buffers = [dirty_buffer()];
    for operation in [
        FileOperation::Delete {
            paths: vec![relative("link"), relative("linked")],
        },
        rename("link", "moved"),
        rename("linked", "moved"),
    ] {
        let plan = MutationPlan::stage(&operation, &root, &buffers);

        assert!(
            plan.as_ref().is_ok_and(|plan| plan.updates().is_empty()),
            "{operation:?}: {plan:?}"
        );
    }
}

#[test]
fn a_copy_of_a_link_is_a_link_with_the_same_content() {
    let outside = TempDir::new("copied-link-targets");
    let target = outside.write("kept", "kept\n");
    let directory = TempDir::new("copied-link");
    directory.dir("sub");
    directory.write("inside", "inside\n");
    for (name, content) in [
        ("dangling", Path::new("no-such-entry")),
        ("outside", target.as_path()),
        ("within", Path::new("inside")),
    ] {
        symlink(content, directory.join(name)).expect("links are supported");

        let outcome = run(&directory, copy_into(name, "sub")).expect("the link stages");

        assert!(matches!(outcome, DurableOutcome::Committed(_)), "{name}");
        assert_eq!(
            fs::read_link(directory.join("sub").join(name)).expect("the copy is a link"),
            content,
            "{name}"
        );
    }
}

#[test]
fn a_directory_never_receives_itself_through_a_link() {
    for mode in [TransferMode::Copy, TransferMode::Move] {
        // The destination leads into the source, or the source into its own
        // descendant, only after the link resolves.
        for (source, destination) in [("dir", "alias"), ("alias/sub", "dir/sub")] {
            let directory = TempDir::new("into-itself-through-link");
            directory.dir("dir");
            directory.dir("dir/sub");
            symlink("dir", directory.join("alias")).expect("links are supported");
            let operation = FileOperation::Transfer {
                mode,
                sources: vec![relative(source)],
                destination: WorktreeDirectoryPath::Relative(relative(destination)),
            };

            let refused = run(&directory, operation.clone());

            assert!(
                matches!(refused, Err(MutationError::IntoDescendant { .. })),
                "{operation:?}: {refused:?}"
            );
        }
    }
}

thread_local! {
    /// Whether the lookups of this test thread ignore the case of a name, as
    /// the default file system of macOS does.
    static IGNORE_CASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Returns the listed spelling of a last name that `path` spells in another
/// case, while the test asks for such a file system.
pub(super) fn ignoring_case(root: &WorktreeRoot, path: &Path) -> Option<PathBuf> {
    if !IGNORE_CASE.get() || root.directory().symlink_metadata(path).is_ok() {
        return None;
    }
    let name = path.file_name()?;
    let parent = parent_of(path);
    let listed = root.directory().read_dir(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    });
    listed.ok()?.filter_map(Result::ok).find_map(|entry| {
        entry
            .file_name()
            .eq_ignore_ascii_case(name)
            .then(|| parent.join(entry.file_name()))
    })
}

/// Lists the names of one directory in order.
fn names_of(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("the directory exists")
        .map(|entry| {
            let entry = entry.expect("the entry is readable");
            entry.file_name().to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn a_rename_that_changes_the_case_alone_respells_the_entry() {
    IGNORE_CASE.set(true);
    for (from, to) in [("readme.md", "README.md"), ("docs", "Docs")] {
        let directory = TempDir::new("case-only");
        directory.write("readme.md", "one\n");
        directory.dir("docs");

        run(&directory, rename(from, to))
            .expect("the respelling is free")
            .expect("the rename succeeds");

        let names = names_of(&directory.path);
        assert!(names.iter().any(|name| name == to), "{names:?}");
        assert_eq!(names.len(), 2, "{names:?}");
    }
}

#[test]
fn another_entry_under_another_case_stays_a_collision() {
    IGNORE_CASE.set(true);
    // A hard link of the origin, and another file.
    for linked in [true, false] {
        let directory = TempDir::new("case-taken");
        let origin = directory.write("a", "one\n");
        if linked {
            fs::hard_link(&origin, directory.join("B")).expect("links are supported");
        } else {
            directory.write("B", "two\n");
        }

        let error = run(&directory, rename("a", "b")).expect_err("another entry holds the name");

        assert!(
            matches!(error, MutationError::Collision { .. }),
            "{error:?}"
        );
        assert_eq!(names_of(&directory.path), ["B", "a"]);
    }
}

#[test]
fn a_named_entry_that_is_gone_or_of_another_kind_refuses() {
    let directory = TempDir::new("named");
    directory.write("file", "one\n");
    directory.dir("directory");
    std::os::unix::fs::symlink("file", directory.join("link")).expect("links are supported");
    let root = root_of(&directory);
    let named = |path: &str, kind, link| {
        check_named(
            &root,
            &[NamedEntry {
                path: relative(path),
                kind,
                link,
            }],
        )
    };

    assert!(named("file", EntryKind::File, LinkKind::Direct).is_ok());
    assert!(named("link", EntryKind::File, LinkKind::Symlink).is_ok());
    for (path, kind, link) in [
        ("directory", EntryKind::File, LinkKind::Direct),
        ("file", EntryKind::Directory, LinkKind::Direct),
        ("link", EntryKind::File, LinkKind::Direct),
        ("file", EntryKind::File, LinkKind::Symlink),
    ] {
        let error = named(path, kind, link).expect_err("the kind differs");
        assert!(
            matches!(error, MutationError::SourceChanged { .. }),
            "{error:?}"
        );
    }
    let error = named("gone", EntryKind::File, LinkKind::Direct).expect_err("nothing is there");
    assert!(matches!(error, MutationError::Missing { .. }), "{error:?}");
}

#[test]
fn a_move_onto_a_loaded_buffer_reports_the_replaced_buffer_or_refuses() {
    for (to_exists, is_modified, is_missing) in [
        (true, false, false),
        (true, true, false),
        (false, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let directory = TempDir::new("replaced");
        directory.write("a", "one\n");
        if to_exists {
            directory.write("b", "two\n");
        }
        let buffer = |id, path: &str, is_modified, is_missing| OpenBuffer {
            id: BufferId::new(id),
            path: relative(path),
            is_modified,
            is_missing,
        };
        let buffers = [
            buffer(1, "a", true, false),
            buffer(2, "b", is_modified, is_missing),
        ];
        let overwrite = Overwrite::Replace(vec![TakenDestination {
            path: relative("b"),
            kind: EntryKind::File,
        }]);

        let outcome = MutationPlan::stage_with(
            &rename("a", "b"),
            &root_of(&directory),
            &buffers,
            &overwrite,
        );

        let case = (to_exists, is_modified, is_missing);
        if is_modified || is_missing {
            let error = outcome.expect_err("the text of b would share its path");
            assert!(
                matches!(error, MutationError::DirtyBuffer { .. }),
                "{case:?}"
            );
            continue;
        }
        let outcome = outcome.expect("the move stages").apply().expect("it moves");
        let replaced = ReplacedBuffer {
            buffer: BufferId::new(2),
            by: BufferId::new(1),
        };
        assert_eq!(outcome.replaced, [replaced], "{case:?}");
    }
}
