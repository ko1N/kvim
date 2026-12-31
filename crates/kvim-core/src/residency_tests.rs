// The tests name one line range in a list on purpose.
#![allow(clippy::single_range_in_vec_init)]

use super::*;

fn lines(ranges: &[Range<usize>]) -> Resident {
    Resident::pinned(ranges.to_vec())
}

#[test]
fn pinned_ranges_ascend_and_merge() {
    assert_eq!(
        lines(&[10..20, 0..3, 3..5, 18..25, 7..7]),
        lines(&[0..5, 10..25]),
    );
}

#[test]
fn every_line_is_resident_without_pins() {
    assert_eq!(Resident::All.check(0..usize::MAX), Ok(()));
}

#[test]
fn a_read_needs_one_range_for_all_its_lines() {
    let resident = lines(&[0..5, 10..25]);
    assert_eq!(resident.check(0..5), Ok(()));
    assert_eq!(resident.check(12..13), Ok(()));
    assert_eq!(resident.check(4..6), Err(NotResident));
    assert_eq!(resident.check(4..11), Err(NotResident));
    assert_eq!(resident.check(25..26), Err(NotResident));
    assert_eq!(
        resident.check(30..30),
        Ok(()),
        "an empty read needs no text"
    );
}

#[test]
fn a_change_moves_the_ranges_behind_it() {
    let mut resident = lines(&[10..20]);
    resident.splice(&[LineSplice {
        first: 2,
        removed: 1,
        inserted: 4,
    }]);
    assert_eq!(resident, lines(&[13..23]));
}

#[test]
fn a_change_inside_a_range_resizes_it() {
    let mut resident = lines(&[10..20, 40..50]);
    resident.splice(&[LineSplice {
        first: 12,
        removed: 3,
        inserted: 0,
    }]);
    assert_eq!(resident, lines(&[10..17, 37..47]));
}

#[test]
fn inserted_lines_at_the_end_of_a_range_are_resident() {
    let mut resident = lines(&[10..20]);
    resident.splice(&[LineSplice {
        first: 20,
        removed: 0,
        inserted: 5,
    }]);
    assert_eq!(resident, lines(&[10..25]));
}

#[test]
fn a_change_that_removes_two_ranges_joins_them() {
    let mut resident = lines(&[10..20, 30..40]);
    resident.splice(&[LineSplice {
        first: 15,
        removed: 20,
        inserted: 1,
    }]);
    assert_eq!(resident, lines(&[10..21]));
}
