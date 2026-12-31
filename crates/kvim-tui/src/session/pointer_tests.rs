//! Tests of the pointer unit. They build no session.

use super::*;

const INTERVAL: Duration = Duration::from_millis(500);

fn at(column: u16, row: u16) -> CellPosition {
    CellPosition::new(column, row)
}

#[test]
fn a_press_ends_the_buffer_drag_and_takes_the_click_before_it() {
    let mut state = PointerState::default();
    let first = state.sidebar_pressed(
        SidebarClickState::Idle,
        PathBuf::from("a.rs"),
        at(1, 1),
        Duration::ZERO,
        INTERVAL,
    );
    assert!(!first);
    let previous = state.begin_press();
    assert!(matches!(previous, SidebarClickState::AwaitingRelease(_)));
    assert!(matches!(
        state.take_sidebar_click(),
        SidebarClickState::Idle
    ));
}

#[test]
fn a_release_at_the_same_cell_arms_the_second_press() {
    let mut state = PointerState::default();
    let path = PathBuf::from("a.rs");
    let _ = state.sidebar_pressed(
        SidebarClickState::Idle,
        path.clone(),
        at(2, 3),
        Duration::ZERO,
        INTERVAL,
    );
    state.release(at(2, 3), Some(path.clone()));
    let previous = state.begin_press();
    assert!(matches!(
        previous,
        SidebarClickState::AwaitingSecondPress(_)
    ));
    assert!(state.sidebar_pressed(
        previous,
        path,
        at(2, 3),
        Duration::from_millis(200),
        INTERVAL
    ));
}

#[test]
fn a_release_elsewhere_or_a_late_second_press_is_no_double_click() {
    let path = PathBuf::from("a.rs");
    let mut state = PointerState::default();
    let _ = state.sidebar_pressed(
        SidebarClickState::Idle,
        path.clone(),
        at(2, 3),
        Duration::ZERO,
        INTERVAL,
    );
    state.release(at(9, 9), Some(path.clone()));
    assert!(matches!(state.begin_press(), SidebarClickState::Idle));

    let _ = state.sidebar_pressed(
        SidebarClickState::Idle,
        path.clone(),
        at(2, 3),
        Duration::ZERO,
        INTERVAL,
    );
    state.release(at(2, 3), Some(path.clone()));
    let previous = state.begin_press();
    assert!(!state.sidebar_pressed(previous, path, at(2, 3), INTERVAL * 2, INTERVAL));
}

#[test]
fn a_gesture_ends_only_through_its_own_idle_value() {
    let mut state = PointerState::default();
    state.set_border(BorderDragState::Pending {
        vertical: None,
        horizontal: None,
        at: at(0, 0),
    });
    state.set_drag(PointerDragState::Idle);
    assert_ne!(state.border(), BorderDragState::Idle);
    state.cancel_drags();
    assert_eq!(state.border(), BorderDragState::Idle);
}
