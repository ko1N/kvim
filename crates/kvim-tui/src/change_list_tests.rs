use super::*;

fn paths(files: &[ListedFile]) -> Vec<(&str, bool)> {
    files
        .iter()
        .map(|file| {
            (
                file.path.to_str().expect("the fixture path is text"),
                file.incoming,
            )
        })
        .collect()
}

#[test]
fn the_incoming_files_come_first_newest_first_and_then_the_committed_files() {
    let mut list = ChangeList::default();
    list.note(PathBuf::from("/w/b"));
    list.note(PathBuf::from("/w/a"));
    list.note(PathBuf::from("/w/c"));
    // A second change makes a file the newest one again.
    list.note(PathBuf::from("/w/b"));
    let committed = [
        (PathBuf::from("/w/a"), GitStatus::Modified),
        (PathBuf::from("/w/d"), GitStatus::Untracked),
    ];
    assert_eq!(
        paths(&list.files(&committed)),
        [
            ("/w/b", true),
            ("/w/c", true),
            ("/w/a", true),
            ("/w/d", false)
        ]
    );
    list.forget(Path::new("/w/a"));
    assert_eq!(
        paths(&list.files(&committed)),
        [
            ("/w/b", true),
            ("/w/c", true),
            ("/w/a", false),
            ("/w/d", false)
        ]
    );
}
