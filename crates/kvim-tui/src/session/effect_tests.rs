use super::*;

#[test]
fn effects_drain_in_the_order_of_their_pushes() {
    let mut effects = Effects::none();
    assert!(effects.is_empty());
    effects.push(1);
    effects.push(2);
    effects.push(3);
    assert_eq!(effects.len(), 3);
    assert_eq!(effects.drain().collect::<Vec<_>>(), vec![1, 2, 3]);
}

#[test]
#[should_panic(expected = "at most 4 effects")]
fn a_fifth_effect_is_a_programming_error() {
    let mut effects = Effects::none();
    for value in 0..=EFFECTS_MAX {
        effects.push(value);
    }
}
