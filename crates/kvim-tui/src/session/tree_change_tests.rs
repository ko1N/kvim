//! Tests for the kinds of a tree change. They build no session.

use kvim_path::{WorktreeDirectoryPath, WorktreeRelativePath};
use kvim_workspace::EntryKind;

use super::*;

fn relative(name: &str) -> WorktreeRelativePath {
    WorktreeRelativePath::new(name).expect("the name is relative")
}

#[test]
fn each_operation_names_its_kind_and_its_first_entry() {
    let create = FileOperation::Create {
        path: relative("new.rs"),
        kind: EntryKind::File,
    };
    assert_eq!(
        ChangeKind::of(&create),
        (ChangeKind::Create, Path::new("new.rs"))
    );

    let delete = FileOperation::Delete {
        paths: vec![relative("a.rs"), relative("b.rs")],
    };
    assert_eq!(
        ChangeKind::of(&delete),
        (ChangeKind::Delete, Path::new("a.rs"))
    );

    let rename = FileOperation::Rename {
        from: relative("old.rs"),
        to: relative("new.rs"),
    };
    assert_eq!(
        ChangeKind::of(&rename),
        (ChangeKind::Rename, Path::new("old.rs"))
    );

    for (mode, kind) in [
        (TransferMode::Copy, ChangeKind::Copy),
        (TransferMode::Move, ChangeKind::Move),
    ] {
        let transfer = FileOperation::Transfer {
            mode,
            sources: vec![relative("src.rs")],
            destination: WorktreeDirectoryPath::Root,
        };
        assert_eq!(ChangeKind::of(&transfer), (kind, Path::new("src.rs")));
    }
}

#[test]
fn an_operation_without_an_entry_names_the_empty_path() {
    let delete = FileOperation::Delete { paths: Vec::new() };
    assert_eq!(ChangeKind::of(&delete), (ChangeKind::Delete, Path::new("")));
}

#[test]
fn every_kind_has_a_progressive_form_and_a_participle() {
    let words = [
        (ChangeKind::Create, "creating", "created"),
        (ChangeKind::Delete, "deleting", "deleted"),
        (ChangeKind::Rename, "renaming", "renamed"),
        (ChangeKind::Copy, "copying", "copied"),
        (ChangeKind::Move, "moving", "moved"),
    ];
    for (kind, progressive, participle) in words {
        assert_eq!(kind.progressive(), progressive);
        assert_eq!(kind.participle(), participle);
    }
}
