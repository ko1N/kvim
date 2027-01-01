//! Tests for the resolution of a named path and for the files outside the root.

use crate::LoadRefusal;
use std::fs;
use std::os::unix::fs::symlink;

use kvim_settings::FileSettings;

use super::*;
use crate::temp::TempDir;
use crate::{FileTarget, OpenError, SaveError, SaveIntent, load_named};
use kvim_path::WorktreeRoot;
use std::sync::Arc;

/// One directory that holds the workspace `ws` and the directory `out`.
fn layout(label: &str) -> (TempDir, Arc<WorktreeRoot>) {
    let base = TempDir::new(label);
    for directory in ["ws/sub", "out/deep"] {
        fs::create_dir_all(base.join(directory)).expect("the test creates its directories");
    }
    base.write("ws/in.txt", "in\n");
    base.write("out/far.txt", "far\n");
    let root = Arc::new(WorktreeRoot::open(base.join("ws")).expect("the workspace opens"));
    (base, root)
}

#[test]
fn a_named_path_resolves_to_the_file_that_the_system_reaches() {
    let (base, _root) = layout("named-resolve");
    symlink("../out/far.txt", base.join("ws/link")).expect("the test creates a link");
    symlink("../out/deep", base.join("ws/dir-link")).expect("the test creates a link");
    symlink("../out/absent", base.join("ws/dangling")).expect("the test creates a link");
    // The temporary directory can itself sit behind a link.
    let real = base.path.canonicalize().expect("the directory resolves");

    for (typed, expected) in [
        ("ws/link", "out/far.txt"),
        ("ws/sub/../../out/far.txt", "out/far.txt"),
        // `..` leaves the real directory of the link, not the typed one.
        ("ws/dir-link/../far.txt", "out/far.txt"),
        ("ws/dangling", "out/absent"),
        ("out/absent/new.txt", "out/absent/new.txt"),
    ] {
        let found = real_path(&real.join(typed)).expect("the path resolves");
        assert_eq!(found, real.join(expected), "{typed}");
    }

    symlink("loop", base.join("out/loop")).expect("the test creates a link");
    for typed in ["out/loop", "out/far.txt/x", "out/absent/../far.txt"] {
        let refused = real_path(&real.join(typed)).expect_err("the path leads to no file");
        assert!(
            matches!(
                (typed, &refused),
                ("out/loop", NamedPathError::LinkLoop) | (_, NamedPathError::NotDirectory)
            ),
            "{typed}: {refused}"
        );
    }
}

#[test]
fn every_name_of_one_file_gives_one_target() {
    let (base, root) = layout("named-one-target");
    symlink("../out/far.txt", base.join("ws/link")).expect("the test creates a link");
    symlink("../ws/in.txt", base.join("out/back")).expect("the test creates a link");
    let open = |typed: &str| -> FileTarget {
        load_named(&root, &root.as_path().join(typed), &FileSettings::default())
            .expect("the file opens")
            .target
    };

    let outside = open("../out/far.txt");
    assert_eq!(outside.relative_path(), None);
    assert_eq!(open("link"), outside);
    assert_eq!(open("sub/../../out/far.txt"), outside);

    let inside = open("in.txt");
    assert!(inside.relative_path().is_some());
    assert_eq!(open("../out/back"), inside);
    assert_eq!(open("../ws/in.txt"), inside);
    assert!(matches!(
        load_named(&root, &root.as_path().join(".."), &FileSettings::default()),
        Err(LoadRefusal::Open(OpenError::Directory))
    ));
}

/// Loads one file outside the root, changes the disk, and saves over it.
fn save_after(change: impl FnOnce(&TempDir), label: &str) -> (TempDir, Result<(), SaveError>) {
    let (base, root) = layout(label);
    let loaded = load_named(
        &root,
        &root.as_path().join("../out/deep/note"),
        &FileSettings::default(),
    )
    .expect("a missing file opens empty");
    fs::write(base.join("out/deep/note"), "first\n").expect("the test writes the file");
    let expected = loaded.target.identity().expect("the file is readable");
    change(&base);
    let outcome = loaded.target.save(
        "mine\n",
        expected,
        SaveIntent::Checked,
        &FileSettings::default(),
        None,
    );
    let outcome = match outcome {
        crate::DurableOutcome::Committed(_) => Ok(()),
        crate::DurableOutcome::Unchanged(error) => Err(error),
        crate::DurableOutcome::Indeterminate(report) => panic!("uncertain save: {report}"),
    };
    (base, outcome)
}

#[test]
fn a_save_outside_writes_only_the_file_that_the_path_still_names() {
    let (base, outcome) = save_after(|_| {}, "named-save");
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(base.join("out/deep/note")).unwrap(),
        "mine\n"
    );

    // The parent moved, and no save follows it.
    let (base, outcome) = save_after(
        |base| fs::rename(base.join("out/deep"), base.join("out/moved")).unwrap(),
        "named-moved",
    );
    assert!(matches!(outcome, Err(SaveError::Write(_))), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(base.join("out/moved/note")).unwrap(),
        "first\n"
    );

    // A link took the place of the parent, so the write would land elsewhere.
    let (base, outcome) = save_after(
        |base| {
            fs::rename(base.join("out/deep"), base.join("out/moved")).unwrap();
            symlink("moved", base.join("out/deep")).unwrap();
        },
        "named-linked-parent",
    );
    assert!(
        matches!(outcome, Err(SaveError::Named(NamedPathError::Replaced))),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(base.join("out/moved/note")).unwrap(),
        "first\n"
    );

    // The same for the file itself.
    let (base, outcome) = save_after(
        |base| {
            fs::remove_file(base.join("out/deep/note")).unwrap();
            symlink("../far.txt", base.join("out/deep/note")).unwrap();
        },
        "named-linked-file",
    );
    assert!(
        matches!(outcome, Err(SaveError::Named(NamedPathError::Replaced))),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(base.join("out/far.txt")).unwrap(),
        "far\n"
    );
}
