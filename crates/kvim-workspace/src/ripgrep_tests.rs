use kvim_path::WorktreeRoot;

use crate::temp::TempDir;

use super::{MatchStream, ParsedMatches, ripgrep_command};

/// Parses one complete output in one part.
fn parse(root: &WorktreeRoot, output: &[u8]) -> ParsedMatches {
    let mut stream = MatchStream::default();
    let mut parsed = stream.push(root, output);
    let rest = stream.finish(root);
    parsed.candidates.extend(rest.candidates);
    parsed.omitted |= rest.omitted;
    parsed
}

fn rows(output: &[u8]) -> Vec<String> {
    let directory = TempDir::new("ripgrep-parse");
    directory.file("src/main.rs", "");
    directory.file("a.rs", "");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");
    parse(&root, output)
        .candidates
        .iter()
        .map(super::Candidate::row)
        .collect()
}

#[test]
fn one_result_line_becomes_one_candidate() {
    assert_eq!(
        rows(b"./src/main.rs\x0012:5:let value = 1;\n"),
        vec!["main.rs:12  src  let value = 1;"]
    );
}

#[test]
fn a_malformed_line_is_dropped_without_a_panic() {
    let output = concat!(
        "no-colons-at-all\n",
        "./a.rs\x00not-a-number:1:text\n",
        "./a.rs\x003:not-a-number:text\n",
        "./a.rs\x000:1:a line number starts at one\n",
        "./a.rs\x001:0:a column starts at one\n",
        ":4:1:the path is empty\n",
        "./a.rs\x005:1\n",
        "\n",
        "./a.rs\x006:1:the only valid line\n",
    );
    assert_eq!(
        rows(output.as_bytes()),
        vec!["a.rs:6  the only valid line"],
        "every malformed line is dropped"
    );
}

#[test]
fn a_truncated_last_line_is_dropped() {
    // The output limit can stop inside one line, so the last record may
    // hold no column and no text.
    assert_eq!(
        rows(b"./a.rs\x001:1:complete\n./b.rs\x002:"),
        vec!["a.rs:1  complete"]
    );
}

#[test]
fn a_text_that_holds_colons_stays_one_field() {
    assert_eq!(
        rows(b"./a.rs\x001:1:let map: Map<K, V> = Map::new();\n"),
        vec!["a.rs:1  let map: Map<K, V> = Map::new();"]
    );
}

#[test]
fn a_record_split_across_parts_stays_one_candidate() {
    let directory = TempDir::new("ripgrep-split");
    directory.file("a.rs", "");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");
    let output = b"./a.rs\x001:1:first\n./a.rs\x002:3:second\n";
    let mut stream = MatchStream::default();
    let mut rows = Vec::new();
    for byte in output {
        let parsed = stream.push(&root, std::slice::from_ref(byte));
        assert!(!parsed.omitted);
        rows.extend(parsed.candidates.iter().map(super::Candidate::row));
    }
    assert_eq!(rows, vec!["a.rs:1  first", "a.rs:2  second"]);
    assert!(!stream.finish(&root).omitted);
}

#[test]
fn the_command_never_reads_standard_input() {
    let directory = TempDir::new("ripgrep-command");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");
    let command = ripgrep_command(&root, "-needle");
    let args: Vec<String> = command
        .args
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&".".to_owned()), "the search names its path");
    let pattern = args
        .iter()
        .position(|value| value == "--regexp")
        .map(|index| args[index + 1].clone());
    assert_eq!(
        pattern,
        Some("-needle".to_owned()),
        "a query that starts with a hyphen stays a pattern"
    );
    for flag in [
        "--no-config",
        "--no-follow",
        "--no-ignore-parent",
        "--no-ignore-global",
    ] {
        assert!(
            args.iter().any(|argument| argument == flag),
            "missing {flag}"
        );
    }
    assert!(command.stdin.is_empty());
}

#[cfg(unix)]
#[test]
fn escaping_and_dangling_records_are_omitted() {
    let directory = TempDir::new("ripgrep-confined");
    let outside = TempDir::new("ripgrep-confined-outside");
    outside.file("outside.rs", "");
    std::os::unix::fs::symlink(outside.join("outside.rs"), directory.join("escape.rs"))
        .expect("the temporary directory supports links");
    std::os::unix::fs::symlink("missing.rs", directory.join("dangling.rs"))
        .expect("the temporary directory supports links");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let ParsedMatches {
        candidates,
        omitted,
    } = parse(
        &root,
        b"./escape.rs\x001:1:outside\n./dangling.rs\x001:1:missing\n",
    );

    assert!(candidates.is_empty());
    assert!(omitted);
}

#[cfg(unix)]
#[test]
fn a_contained_link_record_publishes_its_resolved_identity() {
    let directory = TempDir::new("ripgrep-contained-link");
    directory.file("real.rs", "");
    std::os::unix::fs::symlink("real.rs", directory.join("alias.rs"))
        .expect("the temporary directory supports links");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let ParsedMatches {
        candidates,
        omitted,
    } = parse(&root, b"./alias.rs\x001:1:match\n");

    assert!(!omitted);
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].acceptance(),
        crate::Acceptance::OpenFile {
            path: directory.join("real.rs"),
            line: 0,
            byte_column: 0,
        }
    );
}

#[test]
fn a_cut_last_record_is_dropped_also_when_its_fields_look_complete() {
    // The output limit stopped inside the matched text and inside a line
    // number. Both records parse, and both would open a wrong place.
    assert_eq!(
        rows(b"./a.rs\x001:1:complete\n./a.rs\x0012:3:cut te"),
        vec!["a.rs:1  complete"]
    );
    assert_eq!(rows(b"./a.rs\x0012:3:cut te"), Vec::<String>::new());
}

#[test]
fn a_path_that_holds_colons_stays_one_field() {
    let directory = TempDir::new("ripgrep-colon");
    directory.file("co:1:2/x.txt", "");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let ParsedMatches {
        candidates,
        omitted,
    } = parse(&root, b"./co:1:2/x.txt\x007:3:needle\n");

    assert!(!omitted);
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].acceptance(),
        crate::Acceptance::OpenFile {
            path: directory.join("co:1:2/x.txt"),
            line: 6,
            byte_column: 2,
        }
    );
}

/// Runs one search through the streamed process service of the editor, as
/// the driver does, and returns every part that it published.
async fn search(root: WorktreeRoot, query: &str) -> (Vec<super::Candidate>, bool) {
    use kvim_runtime::{PublicationGate, RequestSlot, Runtime};

    let request = crate::PickerRequest::Search {
        root: std::sync::Arc::new(root),
        query: query.to_owned(),
    };
    let Ok((command, mut stream)) = request.into_search() else {
        panic!("a search runs one command");
    };
    let (runtime, mut events) = Runtime::<crate::PickerResult>::new();
    let handle =
        PublicationGate::default().begin(RequestSlot::new(1), &runtime.cancellation_root());
    let demand = runtime
        .submit_streamed_process(handle, command, super::RIPGREP_PART_BYTES, move |part| {
            stream.publish(part)
        })
        .expect("the runtime holds one free permit");
    let mut found = Vec::new();
    let mut omitted = false;
    loop {
        let result = events
            .recv()
            .await
            .expect("every accepted request produces its parts")
            .result
            .expect("the development shell provides rg");
        let crate::PickerResult::Matches {
            candidates,
            coverage,
            complete,
            ..
        } = result
        else {
            panic!("a search publishes matches: {result:?}");
        };
        found.extend(candidates);
        omitted |= coverage == kvim_ui::CandidateCoverage::Truncated;
        if complete {
            break;
        }
        demand.ask_next();
    }
    runtime.shutdown().await;
    (found, omitted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_with_many_matches_gives_every_match() {
    let directory = TempDir::new("ripgrep-large");
    // The output of the complete search is far above one part and one pipe.
    let content = "needle\n".repeat(1000);
    for index in 0..20 {
        directory.file(&format!("src/file{index}.txt"), &content);
    }
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let (candidates, omitted) = search(root, "needle").await;

    assert_eq!(candidates.len(), 20 * 1000, "nothing is dropped");
    assert!(!omitted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_above_the_column_bound_still_gives_its_start() {
    let directory = TempDir::new("ripgrep-long-line");
    let line = format!("needle {}\n", "x".repeat(super::RIPGREP_COLUMNS_MAX * 2));
    directory.file("src/minified.js", &line);
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let (candidates, _) = search(root, "needle").await;

    assert_eq!(candidates.len(), 1, "a long line is clipped, not omitted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_finds_a_match_below_a_directory_with_colons() {
    let directory = TempDir::new("ripgrep-colon-search");
    directory.file("co:1:2/x.txt", "first\nthe needle\n");
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");

    let (candidates, omitted) = search(root, "needle").await;

    assert!(!omitted);
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].acceptance(),
        crate::Acceptance::OpenFile {
            path: directory.join("co:1:2/x.txt"),
            line: 1,
            byte_column: 4,
        }
    );
}
