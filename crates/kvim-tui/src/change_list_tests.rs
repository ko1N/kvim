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

#[test]
fn the_neighbor_steps_without_a_wrap_and_starts_at_an_end_outside_the_list() {
    let mut list = ChangeList::default();
    list.note(PathBuf::from("/w/b"));
    list.note(PathBuf::from("/w/a"));
    let files = list.files(&[]);
    let name = |file: Option<&ListedFile>| file.map(|file| file.path.clone());
    let a = Path::new("/w/a");
    let b = Path::new("/w/b");
    assert_eq!(name(neighbor(&files, Some(a), true)), Some(b.to_path_buf()));
    assert_eq!(name(neighbor(&files, Some(b), true)), None);
    assert_eq!(name(neighbor(&files, Some(a), false)), None);
    assert_eq!(name(neighbor(&files, None, true)), Some(a.to_path_buf()));
    assert_eq!(name(neighbor(&files, None, false)), Some(b.to_path_buf()));
    assert_eq!(name(neighbor(&[], None, true)), None);
}

#[test]
fn a_gone_file_leaves_the_list_only_when_a_burst_created_it() {
    let mut list = ChangeList::default();
    list.note_created(PathBuf::from("/w/.a.tmp"));
    list.note(PathBuf::from("/w/b"));
    list.forget_passed(Path::new("/w/.a.tmp"));
    list.forget_passed(Path::new("/w/b"));
    assert_eq!(paths(&list.files(&[])), [("/w/b", true)]);

    // A forgotten file that a later burst names again counts as existing.
    list.note_created(PathBuf::from("/w/c"));
    list.forget(Path::new("/w/c"));
    list.note(PathBuf::from("/w/c"));
    list.forget_passed(Path::new("/w/c"));
    assert_eq!(paths(&list.files(&[])), [("/w/c", true), ("/w/b", true)]);
}
