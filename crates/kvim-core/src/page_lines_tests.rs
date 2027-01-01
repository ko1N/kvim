use super::*;
use crate::page_index::{count_breaks, offset_after_break};

#[test]
fn the_table_agrees_with_a_scan_of_the_page() {
    // The page starts inside a character and holds each kind of line.
    let text = "\u{20ac}one\n\n\u{e9}\u{1f600}two\r\nlast \u{e9}";
    let page: Arc<[u8]> = Arc::from(&text.as_bytes()[1..]);
    let bytes = &page[..];
    let table = LineTable::build(&page, bytes.len());

    for number in 1..=count_breaks(bytes) {
        let at = offset_after_break(bytes, number).unwrap();
        let position = table.after_break(number).unwrap();
        assert_eq!(position.at, at);
        assert_eq!(position.chars, count_chars(&bytes[..at]));
    }
    assert_eq!(table.after_break(0), None);
    assert_eq!(table.after_break(count_breaks(bytes) + 1), None);

    for at in (0..=bytes.len()).filter(|at| bytes.get(*at).is_none_or(|b| !is_continuation(*b))) {
        let expected = PagePosition {
            at,
            chars: count_chars(&bytes[..at]),
            breaks: count_breaks(&bytes[..at]),
        };
        assert_eq!(table.at_byte(bytes, at), expected);
        if at < bytes.len() {
            assert_eq!(table.at_char(bytes, expected.chars), Some(expected));
        }
    }
    assert_eq!(table.at_char(bytes, count_chars(bytes)), None);
}

#[test]
fn the_tables_keep_the_last_pages_and_follow_new_bytes() {
    let tables = LineTables::default();
    let page: Arc<[u8]> = Arc::from(&b"a\nb\n"[..]);
    let first = tables.table(7, &page, page.len());
    assert!(Arc::ptr_eq(&first, &tables.table(7, &page, page.len())));

    // The same page number with other bytes is another page state.
    let other: Arc<[u8]> = Arc::from(&b"a\n"[..]);
    assert_eq!(tables.table(7, &other, other.len()).after_break(2), None);

    for number in 0..LINE_TABLE_PAGES as u64 {
        let _table = tables.table(number, &page, page.len());
    }
    assert_eq!(tables.0.lock().unwrap().len(), LINE_TABLE_PAGES);
}
