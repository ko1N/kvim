use super::*;

#[test]
fn the_percent_is_unknown_before_the_worker_knows_the_size() {
    let progress = LoadProgress::default();
    assert_eq!(progress.percent(), None);
    assert_eq!(progress.clone().percent(), None);
}

#[test]
fn the_percent_follows_the_read_bytes() {
    let progress = LoadProgress::default();
    let shown = progress.clone();

    progress.record(0, 400);
    assert_eq!(shown.percent(), Some(0));
    progress.record(148, 400);
    assert_eq!(shown.percent(), Some(37));
    progress.record(400, 400);
    assert_eq!(shown.percent(), Some(100));
    // A file that grew during the read shows no more than the whole.
    progress.record(450, 400);
    assert_eq!(shown.percent(), Some(100));
}

#[test]
fn an_empty_file_is_read_completely() {
    let progress = LoadProgress::default();
    progress.record(0, 0);
    assert_eq!(progress.percent(), Some(100));
}
