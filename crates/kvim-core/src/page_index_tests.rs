use super::*;

fn page(fill: u8) -> Vec<u8> {
    vec![fill; PAGE_BYTES]
}

#[test]
fn a_summary_counts_a_character_in_the_page_of_its_first_byte() {
    let text = "a\u{20ac}".as_bytes();
    let head = PageSummary::scan(&text[..2], 0);
    let tail = PageSummary::scan(&text[2..], 0);
    assert_eq!((head.chars(), head.partial_tail), (2, 1));
    assert_eq!((tail.chars(), tail.partial_tail), (0, 0));
    for cut in 0..=text.len() {
        let partial = PageSummary::scan(&text[..cut], 0).partial_tail;
        assert_eq!(
            partial,
            if cut == 2 || cut == 3 {
                cut as u8 - 1
            } else {
                0
            }
        );
    }
    assert_eq!(
        PageSummary::scan("x\u{1f600}".as_bytes(), 0).partial_tail,
        0
    );
}

#[test]
fn the_text_ends_in_front_of_a_partial_character() {
    let mut first = page(b'a');
    first[PAGE_BYTES - 1] = 0xC3;
    let mut index = PageIndex::new();
    index
        .extend(PageNumber::new(0), [PageSummary::scan(&first, 1)])
        .unwrap();
    assert_eq!(index.text_end().get(), PAGE - 1);
    assert_eq!(index.chars(), PAGE - 1);
    index
        .extend(PageNumber::new(1), [PageSummary::scan(&[0xB6, b'\n'], 2)])
        .unwrap();
    assert_eq!(index.text_end().get(), PAGE + 2);
    assert_eq!(index.chars(), PAGE + 1);
    assert_eq!(index.line_breaks(), 1);
    assert!(index.ends_with_line_break());
    assert_eq!(index.page_of_char(PAGE - 1), 0);
    assert_eq!(index.page_of_char(PAGE), 1);
    assert_eq!(index.page_of_break(1), 1);
}

#[test]
fn a_growing_file_replaces_its_short_last_page() {
    let mut index = PageIndex::new();
    index
        .extend(PageNumber::new(0), [PageSummary::scan(b"ab\n", 1)])
        .unwrap();
    assert_eq!(
        index.extend(PageNumber::new(1), [PageSummary::scan(b"c", 2)]),
        Err(PageIndexError::ShortPage { page: 0 })
    );
    assert_eq!(
        index.extend(PageNumber::new(0), [PageSummary::scan(b"a", 2)]),
        Err(PageIndexError::Shrinks { page: 0 })
    );
    assert_eq!(
        index.extend(PageNumber::new(3), [PageSummary::scan(b"a", 2)]),
        Err(PageIndexError::NotAtTheEnd { first: 3, pages: 1 })
    );
    assert_eq!(index.len_bytes().get(), 3);
    index
        .extend(PageNumber::new(0), [PageSummary::scan(b"ab\ncd\n", 3)])
        .unwrap();
    assert_eq!((index.page_count(), index.line_breaks()), (1, 2));
    assert_eq!(index.totals(PageNumber::new(0)).unwrap().checksum, 3);
    assert_eq!(index.totals(PageNumber::new(1)), None);
}

#[test]
fn a_clone_shares_the_parts_and_keeps_its_own_end() {
    let mut index = PageIndex::new();
    let full = PageSummary::scan(&page(b'\n'), 0);
    index
        .extend(PageNumber::new(0), (0..PART_PAGES + 2).map(|_| full))
        .unwrap();
    let before = index.clone();
    index
        .extend(PageNumber::new(index.page_count()), [full])
        .unwrap();
    assert!(Arc::ptr_eq(&before.parts[0], &index.parts[0]));
    assert_eq!(before.page_count() + 1, index.page_count());
    assert_eq!(before.line_breaks() + PAGE, index.line_breaks());
    assert_eq!(index.iter().count() as u64, index.page_count());
}

#[test]
fn stored_totals_rebuild_the_index_or_are_rejected() {
    let mut index = PageIndex::new();
    index
        .extend(
            PageNumber::new(0),
            [
                PageSummary::scan(&page(b'\n'), 4),
                PageSummary::scan(b"x\n", 5),
            ],
        )
        .unwrap();
    let totals: Vec<PageTotals> = index.iter().collect();
    let rebuilt = PageIndex::from_totals(totals.clone(), index.len_bytes(), true).unwrap();
    assert_eq!(rebuilt, index);

    let wrong_len = PageIndex::from_totals(totals.clone(), FileOffset::new(PAGE), true);
    assert_eq!(wrong_len, Err(PageIndexError::Inconsistent));
    let mut descending = totals;
    descending[1].chars = 0;
    let result = PageIndex::from_totals(descending, index.len_bytes(), true);
    assert_eq!(result, Err(PageIndexError::Inconsistent));
}

#[test]
fn the_word_scans_agree_with_a_scan_of_each_byte() {
    let text = "a\n\u{e9}\r\n\u{20ac}\n\n\u{1f600}xyz\n".repeat(7);
    let bytes = text.as_bytes();
    for start in 0..9 {
        for end in start..bytes.len() {
            let part = &bytes[start..end];
            let chars: Vec<usize> = (0..part.len())
                .filter(|at| !is_continuation(part[*at]))
                .collect();
            let breaks: Vec<usize> = (0..part.len()).filter(|at| part[*at] == b'\n').collect();
            assert_eq!(count_chars(part), chars.len() as u64);
            assert_eq!(count_breaks(part), breaks.len() as u64);
            for nth in [
                0,
                1,
                chars.len() / 2,
                chars.len().saturating_sub(1),
                chars.len(),
            ] {
                assert_eq!(char_offset(part, nth as u64), chars.get(nth).copied());
            }
            for nth in [0, 1, breaks.len() / 2 + 1, breaks.len(), breaks.len() + 1] {
                let expected = breaks.get(nth.wrapping_sub(1)).map(|at| at + 1);
                assert_eq!(offset_after_break(part, nth as u64), expected);
            }
        }
    }
}
