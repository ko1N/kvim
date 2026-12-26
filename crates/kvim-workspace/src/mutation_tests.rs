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
    directory.dir("into");

    run(&directory, copy_into("private", "into"))
        .expect("the directory stages")
        .expect("the copy succeeds");

    assert_eq!(mode_of(&directory.join("into/private")), 0o700);
    assert_eq!(mode_of(&directory.join("into/private/file")), 0o600);
}

#[test]
fn a_copy_of_a_named_pipe_is_refused_without_a_wait() {
    let directory = TempDir::new("copy-pipe");
    let source = directory.dir("source");
    make_fifo(&source.join("pipe"));
    make_fifo(&directory.join("alone"));
    directory.dir("into");

    for name in ["alone", "source"] {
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
