use kvim_core::{BufferGeneration, BufferRevision, BufferVersion};

use super::*;

fn revision(version: u64) -> BufferRevision {
    BufferRevision::new(
        BufferGeneration::from_number(1),
        BufferVersion::from_number(version),
    )
}

fn replayed(start: &str, changes: &[LoggedChange]) -> Replayed {
    let entries: Vec<u8> = changes.iter().flat_map(LoggedChange::encode).collect();
    replay(start, revision(0), &mut Reader::new(&entries))
}

#[test]
fn a_change_spans_only_the_differing_bytes() {
    let change = LoggedChange::between("one two three", "one 2 three", revision(1))
        .expect("the texts differ");
    assert_eq!(
        (
            change.start,
            change.removed.as_str(),
            change.inserted.as_str()
        ),
        (4, "two", "2")
    );
    assert!(LoggedChange::between("same", "same", revision(1)).is_none());
}

#[test]
fn a_change_keeps_characters_whole() {
    // "é" and "è" share their first byte, and "ü" and "ù" share theirs.
    let change = LoggedChange::between("aéb", "aèb", revision(1)).expect("the texts differ");
    assert_eq!(
        (change.removed.as_str(), change.inserted.as_str()),
        ("é", "è")
    );
    let change = LoggedChange::between("üx", "ùx", revision(1)).expect("the texts differ");
    assert_eq!((change.start, change.inserted.as_str()), (0, "ù"));
}

#[test]
fn the_replay_applies_each_change_in_order() {
    let texts = ["", "first\n", "first\nsecond\n", "1st\nsecond\n", "1st\n"];
    let changes: Vec<LoggedChange> = texts
        .windows(2)
        .zip(1..)
        .map(|(pair, version)| {
            LoggedChange::between(pair[0], pair[1], revision(version)).expect("the texts differ")
        })
        .collect();
    let replay = replayed("", &changes);
    assert_eq!(replay.text, "1st\n");
    assert_eq!(replay.revision, revision(4));
}

#[test]
fn the_replay_crosses_the_parts_of_a_long_text() {
    let start = "a".repeat(5 * PART_BYTES);
    let mut joined = start.clone();
    joined.replace_range(PART_BYTES - 2..3 * PART_BYTES + 2, "joined");
    let mut tail = joined.clone();
    tail.push_str("tail");
    let changes = [
        LoggedChange::between(&start, &joined, revision(1)).expect("the texts differ"),
        LoggedChange::between(&joined, &tail, revision(2)).expect("the texts differ"),
    ];
    assert_eq!(replayed(&start, &changes).text, tail);
}

#[test]
fn a_damaged_entry_keeps_the_changes_in_front_of_it() {
    let first = LoggedChange::between("a\n", "ab\n", revision(1)).expect("the texts differ");
    let second = LoggedChange::between("ab\n", "abc\n", revision(2)).expect("the texts differ");
    let mut entries = first.encode();
    let valid = entries.len();
    let mut torn = second.encode();
    torn.truncate(torn.len() - 1);
    entries.extend_from_slice(&torn);
    let replay = replay("a\n", revision(0), &mut Reader::new(&entries));
    assert_eq!(
        (replay.text.as_str(), replay.revision, replay.valid_bytes),
        ("ab\n", revision(1), valid)
    );

    // A change whose replaced text is not in the text ends the replay too.
    let foreign = LoggedChange::between("x\n", "y\n", revision(1)).expect("the texts differ");
    let replay = replayed("a\n", &[foreign, first]);
    assert_eq!((replay.text.as_str(), replay.valid_bytes), ("a\n", 0));
}
