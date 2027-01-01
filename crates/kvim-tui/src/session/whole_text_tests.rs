use super::*;

#[test]
fn each_side_change_is_one_crossing() {
    let buffer = BufferId::new(1);
    let mut state = WholeText::default();
    assert_eq!(state.record(buffer, false), None);
    assert_eq!(state.record(buffer, true), Some(Crossing::Above));
    assert_eq!(state.record(buffer, true), None);
    assert_eq!(state.record(buffer, false), Some(Crossing::Below));
    assert_eq!(state.record(buffer, false), None);
}

#[test]
fn a_closed_buffer_starts_below() {
    let buffer = BufferId::new(1);
    let mut state = WholeText::default();
    state.record(buffer, true);
    state.forget(buffer);
    assert_eq!(state.record(buffer, false), None);
}
