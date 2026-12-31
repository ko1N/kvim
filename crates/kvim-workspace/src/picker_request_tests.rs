use kvim_path::{WorktreeConfinementError, WorktreeRelativePath, WorktreeRoot};

use tokio_util::sync::CancellationToken;

use super::{PREVIEW_CONTEXT_LINES, PreviewError, read_preview};
use crate::temp::{TempDir, bounded, make_fifo};

/// The rows of the preview pane in these tests.
const ROWS: usize = 40;

fn preview(dir: &TempDir, path: &str, line: usize) -> Result<super::Preview, PreviewError> {
    let root = WorktreeRoot::open(&dir.path).expect("the fixture root exists");
    let path = WorktreeRelativePath::new(path).expect("the fixture path is valid");
    read_preview(&root, &path, (line, ROWS), &CancellationToken::new())
}

#[test]
fn the_preview_shows_the_region_around_the_line() {
    let dir = TempDir::new("preview-region");
    let text: String = (0..64).map(|index| format!("line {index}\n")).collect();
    dir.file("src/main.rs", &text);
    let preview = preview(&dir, "src/main.rs", 40).expect("the file holds text");
    assert_eq!(preview.first_line, 40 - PREVIEW_CONTEXT_LINES);
    assert_eq!(preview.lines.first().map(String::as_str), Some("line 32"));
    assert!(preview.lines.len() <= ROWS);
    assert!(!preview.truncated);
}

#[test]
fn a_line_above_the_file_end_shows_the_last_region() {
    let dir = TempDir::new("preview-end");
    dir.file("a.rs", "one\ntwo\n");
    let preview = preview(&dir, "a.rs", 900).expect("the file holds text");
    assert!(preview.lines.is_empty(), "the region starts after the text");
}

#[test]
fn a_binary_file_reports_an_unsupported_preview() {
    let dir = TempDir::new("preview-binary");
    let path = dir.join("binary");
    std::fs::write(&path, [0_u8, 1, 2, 3]).expect("the temporary directory is writable");
    assert!(matches!(
        preview(&dir, "binary", 0),
        Err(PreviewError::Unsupported)
    ));
}

#[test]
fn a_missing_file_reports_a_read_failure() {
    let dir = TempDir::new("preview-missing");
    assert!(matches!(
        preview(&dir, "absent", 0),
        Err(PreviewError::Read(_))
    ));
}

#[test]
fn the_preview_holds_at_most_the_rows_of_the_pane() {
    let dir = TempDir::new("preview-rows");
    dir.file("lines.rs", &"line\n".repeat(ROWS * 3));

    let preview = preview(&dir, "lines.rs", 0).expect("the file holds text");

    assert_eq!(preview.lines.len(), ROWS);
    assert!(!preview.truncated, "the rows end the read, not a bound");
}

#[test]
fn a_region_far_into_a_large_file_is_read_line_by_line() {
    let dir = TempDir::new("preview-large");
    // The file is far above the former read bound of 128 KiB.
    let text: String = (0..100_000)
        .map(|index| format!("line {index}\n"))
        .collect();
    dir.file("large.rs", &text);

    let preview = preview(&dir, "large.rs", 90_000).expect("the file holds text");

    assert_eq!(preview.first_line, 90_000 - PREVIEW_CONTEXT_LINES);
    assert_eq!(
        preview.lines.first().map(String::as_str),
        Some("line 89992")
    );
}

#[test]
fn a_cancelled_preview_stops_with_a_read_failure() {
    let dir = TempDir::new("preview-cancel");
    dir.file("a.rs", "one\n");
    let root = WorktreeRoot::open(&dir.path).expect("the fixture root exists");
    let path = WorktreeRelativePath::new("a.rs").expect("the fixture path is valid");
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let result = read_preview(&root, &path, (0, ROWS), &cancellation);

    assert!(matches!(result, Err(PreviewError::Read(_))));
}

#[test]
fn the_preview_reports_character_clipping() {
    let dir = TempDir::new("preview-character-bound");
    dir.file("line.rs", &"x".repeat(super::PREVIEW_LINE_CHARS_MAX + 1));

    let preview = preview(&dir, "line.rs", 0).expect("the file holds text");

    assert_eq!(
        preview.lines[0].chars().count(),
        super::PREVIEW_LINE_CHARS_MAX
    );
    assert!(preview.truncated);
}

#[cfg(unix)]
#[test]
fn escaping_dangling_and_looping_preview_links_are_rejected() {
    let dir = TempDir::new("preview-link-failures");
    let outside = TempDir::new("preview-link-failures-outside");
    outside.file("outside.rs", "outside\n");
    std::os::unix::fs::symlink(outside.join("outside.rs"), dir.join("escape.rs"))
        .expect("the temporary directory supports links");
    std::os::unix::fs::symlink("missing.rs", dir.join("dangling.rs"))
        .expect("the temporary directory supports links");
    std::os::unix::fs::symlink("loop-b.rs", dir.join("loop-a.rs"))
        .expect("the temporary directory supports links");
    std::os::unix::fs::symlink("loop-a.rs", dir.join("loop-b.rs"))
        .expect("the temporary directory supports links");

    assert!(matches!(
        preview(&dir, "escape.rs", 0),
        Err(PreviewError::Confinement(WorktreeConfinementError::Escape))
    ));
    assert!(matches!(
        preview(&dir, "dangling.rs", 0),
        Err(PreviewError::Confinement(
            WorktreeConfinementError::DanglingLink
        ))
    ));
    assert!(matches!(
        preview(&dir, "loop-a.rs", 0),
        Err(PreviewError::Confinement(
            WorktreeConfinementError::LinkLoop
        ))
    ));
}

#[test]
fn a_named_pipe_has_no_preview_and_holds_no_worker() {
    let dir = TempDir::new("preview-pipe");
    make_fifo(&dir.join("pipe"));

    let result = bounded(move || preview(&dir, "pipe", 0).map(drop));

    assert!(
        matches!(result, Err(PreviewError::Unsupported)),
        "{result:?}"
    );
}

#[test]
fn a_rank_returns_the_best_rows_and_counts_every_match() {
    let dir = TempDir::new("picker-rank");
    let root = WorktreeRoot::open(&dir.path).expect("the fixture root exists");
    let listing: Vec<super::Candidate> = (0..100)
        .map(|index| {
            let path = WorktreeRelativePath::new(format!("file{index}.rs"))
                .expect("the fixture path is valid");
            super::Candidate::file(&root, path)
        })
        .collect();
    let request = super::PickerRequest::Rank {
        listing: listing.into(),
        query: "file1".to_owned(),
        rows: 3,
    };

    let super::PickerResult::Ranked {
        query,
        candidates,
        matched,
        total,
    } = request.run(&CancellationToken::new())
    else {
        panic!("a rank publishes ranked rows");
    };

    assert_eq!(query, "file1");
    assert_eq!(
        candidates.len(),
        3,
        "the rank keeps the rows that the list wants"
    );
    assert_eq!(
        candidates[0].name(),
        "file1.rs",
        "the best match comes first"
    );
    // A fuzzy query keeps `file1`, `file10` to `file19`, and each `file<n>1`.
    assert_eq!(matched, 19);
    assert_eq!(total, 100);
}
