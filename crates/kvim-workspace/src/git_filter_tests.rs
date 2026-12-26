use super::*;

/// Returns one `git config --list -z` answer of name and value pairs.
fn listing(records: &[&str]) -> Vec<u8> {
    let mut listing = Vec::new();
    for record in records {
        listing.extend_from_slice(record.as_bytes());
        listing.push(0);
    }
    listing
}

#[test]
fn a_driver_converts_content_by_its_last_values() {
    // The records use the form of Git: a line break separates name and value.
    let cases: &[(&[&str], bool)] = &[
        (&["filter.a.clean\ncat"], true),
        (&["filter.a.process\ncat"], true),
        // A Boolean variable without a value is true.
        (&["filter.a.required"], true),
        (&["filter.a.required\nFalse"], false),
        (&["filter.a.smudge\ncat"], false),
        (&["filter.a.clean\ncat", "filter.a.clean\n"], false),
        (&["filter.clean\ncat", "core.pager\ncat"], false),
    ];
    for (records, expected) in cases {
        let drivers = FilterDrivers::parse(&listing(records));
        assert_eq!(drivers.any_converts(), *expected, "{records:?}");
    }
}

#[test]
fn only_a_path_of_a_converting_driver_is_filtered() {
    let drivers = FilterDrivers::parse(&listing(&[
        "filter.Two.Dots.clean\ncat",
        "filter.idle.smudge\ncat",
    ]));
    let answer = listing(&[
        "a",
        "filter",
        "Two.Dots",
        "b",
        "filter",
        "idle",
        "c",
        "filter",
        "unspecified",
    ]);

    let filtered: Vec<&OsStr> = drivers.filtered(&answer).into_iter().collect();

    assert_eq!(filtered, [OsStr::new("a")]);
}
