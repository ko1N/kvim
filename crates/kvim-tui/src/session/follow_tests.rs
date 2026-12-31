use ratatui::layout::Rect;

use kvim_ui::{ChildSide, Orientation, WindowLimits, WindowTree};

use super::*;

/// Returns two distinct window identities.
fn two_windows() -> (WindowId, WindowId) {
    let mut tree = WindowTree::new("editor", Rect::new(0, 0, 80, 24), WindowLimits::default());
    let first = tree.focused_window();
    let second = tree
        .split(Orientation::Vertical, ChildSide::Second)
        .expect("an 80-cell tree splits");
    (first, second)
}

fn change(buffer: u32, line: usize) -> FollowTarget {
    FollowTarget::Buffer {
        buffer: BufferId::new(buffer),
        line,
    }
}

#[test]
fn the_toggle_turns_follow_on_off_and_resumes_a_paused_window() {
    let (first, second) = two_windows();
    let mut follow = FollowWindow::default();
    assert_eq!(follow.toggle(first), FollowToggle::On);
    assert_eq!(follow.window(), Some(first));
    assert!(follow.due().is_none(), "turning follow on moves nothing");

    follow.note_change(BufferId::new(1), None, 4, false);
    assert_eq!(follow.due(), Some((first, &change(1, 4))));
    follow.moved();
    assert!(follow.pause());
    assert!(!follow.pause(), "a second pause changes nothing");
    follow.note_change(BufferId::new(2), None, 7, false);
    assert!(follow.due().is_none(), "a paused window does not move");
    assert_eq!(follow.label(3), "follow paused 3");

    assert_eq!(follow.toggle(first), FollowToggle::Resumed);
    assert_eq!(
        follow.due(),
        Some((first, &change(2, 7))),
        "the resume jumps to the newest change"
    );
    assert_eq!(follow.label(3), "follow 3");

    assert_eq!(
        follow.toggle(second),
        FollowToggle::On,
        "another window takes follow"
    );
    assert_eq!(follow.window(), Some(second));
    assert_eq!(follow.toggle(second), FollowToggle::Off);
    assert_eq!(follow.window(), None);
    assert!(!follow.pause(), "no window follows");
}

#[test]
fn the_newest_change_wins_and_a_burst_shows_the_file_that_the_watcher_named_last() {
    let (window, _) = two_windows();
    let mut follow = FollowWindow::default();
    let _ = follow.toggle(window);
    follow.note_burst(Some(PathBuf::from("/w/b.rs")));
    follow.note_file(PathBuf::from("/w/b.rs"));
    follow.note_change(BufferId::new(1), Some(Path::new("/w/a.rs")), 2, true);
    assert_eq!(
        follow.due(),
        Some((window, &FollowTarget::File(PathBuf::from("/w/b.rs")))),
        "a check of another file of the burst takes no move"
    );
    follow.note_change(BufferId::new(1), Some(Path::new("/w/a.rs")), 2, false);
    assert_eq!(
        follow.due(),
        Some((window, &change(1, 2))),
        "a change from another origin is newer"
    );
    follow.note_burst(Some(PathBuf::from("/w/a.rs")));
    follow.note_change(BufferId::new(1), Some(Path::new("/w/a.rs")), 5, true);
    assert_eq!(follow.due(), Some((window, &change(1, 5))));
}

#[test]
fn the_preview_buffer_is_replaced_until_the_user_touches_it() {
    let (window, _) = two_windows();
    let mut follow = FollowWindow::default();
    let _ = follow.toggle(window);
    follow.note_file(PathBuf::from("/w/a.rs"));
    follow.opened(FollowOpen {
        path: PathBuf::from("/w/a.rs"),
        previous: None,
    });
    assert!(follow.due().is_none(), "the open takes the move");
    assert!(follow.opening().is_some());
    assert_eq!(follow.take_preview(BufferId::new(1)), None);
    assert!(follow.opening().is_none());
    assert_eq!(
        follow.take_preview(BufferId::new(2)),
        Some(BufferId::new(1)),
        "the next file replaces the untouched preview"
    );
    follow.touch(BufferId::new(2));
    assert_eq!(
        follow.preview(),
        None,
        "a touched preview is a normal buffer"
    );
    assert_eq!(follow.take_preview(BufferId::new(3)), None);

    follow.note_change(BufferId::new(3), None, 0, false);
    follow.forget_buffer(BufferId::new(3));
    assert_eq!(follow.preview(), None);
    assert!(follow.due().is_none(), "a closed buffer is no target");
    follow.forget_window();
    assert_eq!(follow.window(), None);
}
