//! The effects that a unit returns to the coordinator.
//!
//! A unit that needs another unit, or the coordinator, to change state returns
//! a bounded inline list of typed effects. The coordinator applies each effect
//! at once, in list order, inside the same reduction. No effect is stored in a
//! field or survives a reduction (D-039).
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "the units of the next steps return these types")
)]

use super::types::Redraw;

/// The most effects that one unit call returns, a structural bound of D-039.
///
/// A call that needs more effects cuts its unit in the wrong place.
pub(super) const EFFECTS_MAX: usize = 4;

/// A bounded inline list of effects, without allocation.
#[derive(Debug)]
#[must_use]
pub(super) struct Effects<E> {
    items: [Option<E>; EFFECTS_MAX],
    len: usize,
}

impl<E> Effects<E> {
    /// Creates the list of a call that needs no other unit.
    pub(super) const fn none() -> Self {
        Self {
            items: [None, None, None, None],
            len: 0,
        }
    }

    /// Creates the list of a call that needs one effect.
    pub(super) fn one(effect: E) -> Self {
        let mut effects = Self::none();
        effects.push(effect);
        effects
    }

    /// Appends one effect.
    ///
    /// # Panics
    ///
    /// Panics when the list already holds [`EFFECTS_MAX`] effects. A fifth
    /// effect is a programming error: the cut of the unit is wrong.
    pub(super) fn push(&mut self, effect: E) {
        assert!(
            self.len < EFFECTS_MAX,
            "one unit call returns at most {EFFECTS_MAX} effects"
        );
        self.items[self.len] = Some(effect);
        self.len += 1;
    }

    /// Returns the number of effects.
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// Reports whether the list holds no effect.
    pub(super) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Takes the effects in the order of their pushes.
    pub(super) fn drain(self) -> impl Iterator<Item = E> {
        self.items.into_iter().flatten()
    }
}

/// What a unit method returns when it can need the coordinator.
#[derive(Debug)]
#[must_use]
pub(super) struct Step<E> {
    /// Whether the visible state changed.
    pub(super) redraw: Redraw,
    /// The effects that the coordinator applies, in order.
    pub(super) effects: Effects<E>,
}

impl<E> Step<E> {
    /// Creates a step that needs no other unit.
    pub(super) const fn done(redraw: Redraw) -> Self {
        Self {
            redraw,
            effects: Effects::none(),
        }
    }
}

#[cfg(test)]
#[path = "effect_tests.rs"]
mod tests;
