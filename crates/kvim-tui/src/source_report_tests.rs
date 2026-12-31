use super::*;

fn hunk(old: (usize, usize), new: (usize, usize)) -> LineHunk {
    LineHunk {
        old: LineSpan::new(old.0, old.1),
        new: LineSpan::new(new.0, new.1),
    }
}

#[test]
fn host_ranges_take_the_old_lines_of_the_hunks_that_they_touch() {
    let computed = [hunk((1, 2), (1, 3)), hunk((5, 6), (6, 7))];
    let ranges = [SourceChangeRange::new(6, 6), SourceChangeRange::new(0, 2)];
    assert_eq!(
        host_hunks(&ranges, &computed, 8),
        Some(vec![hunk((1, 2), (0, 3)), hunk((5, 6), (6, 7))])
    );
}

#[test]
fn a_host_range_outside_every_hunk_names_an_empty_old_span() {
    let computed = [hunk((1, 2), (1, 4))];
    let ranges = [SourceChangeRange::new(6, 6)];
    assert_eq!(
        host_hunks(&ranges, &computed, 8),
        Some(vec![hunk((4, 4), (6, 7))])
    );
}

#[test]
fn ranges_that_leave_the_text_or_name_nothing_keep_the_computed_hunks() {
    let computed = [hunk((0, 1), (0, 1))];
    assert_eq!(
        host_hunks(&[SourceChangeRange::new(2, 3)], &computed, 3),
        None
    );
    assert_eq!(host_hunks(&[], &computed, 3), None);
}
