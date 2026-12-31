use super::*;

#[test]
fn a_host_overlay_never_shows_rows() {
    let mut overlay = WhichKey::new(false);
    assert!(!overlay.is_embedded());
    assert!(!overlay.show(None));
    assert!(overlay.rows().is_none());
}

#[test]
fn rows_show_and_hide_with_one_change_each() {
    let mut overlay = WhichKey::new(true);
    assert!(overlay.is_embedded() && !overlay.is_showing());
    assert!(!overlay.show(None));
    assert!(overlay.show(Some(Vec::new())));
    assert!(overlay.is_showing());
    assert!(!overlay.show(Some(Vec::new())));
    assert!(overlay.show(None));
    assert!(!overlay.is_showing() && overlay.is_embedded());
}

#[test]
fn leaving_the_overlay_to_the_host_removes_the_rows() {
    let mut overlay = WhichKey::new(true);
    assert!(overlay.show(Some(Vec::new())));
    overlay.set_embedded(false);
    assert_eq!(overlay, WhichKey::Disabled);
    overlay.set_embedded(true);
    assert_eq!(overlay, WhichKey::Hidden);
}
