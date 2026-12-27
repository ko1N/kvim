use kvim_language::{DiagnosticSeverity, SourceSpan};

use super::*;

/// One finding that covers the lines from `first` to `last`.
fn finding(first: u32, last: u32) -> Diagnostic {
    Diagnostic {
        span: SourceSpan {
            start: DocumentPosition::new(first, 0),
            end: DocumentPosition::new(last, 1),
        },
        severity: DiagnosticSeverity::Error,
        message: format!("{first} to {last}"),
        source: "server".to_owned(),
    }
}

/// One finding on each line, and one that spans the whole file, which starts
/// first and therefore defeats a search by start lines alone.
fn file(lines: u32) -> FindingIndex {
    let mut list = vec![finding(0, lines)];
    list.extend((0..lines).map(|line| finding(line, line + line % 3)));
    list.sort_by_key(|diagnostic| diagnostic.span.start);
    FindingIndex::new(list)
}

#[test]
fn a_range_of_lines_finds_every_finding_that_covers_it() {
    let findings = file(200);
    for (first, last) in [(0, 0), (1, 3), (57, 90), (199, 199), (200, 400), (500, 600)] {
        let expected: Vec<&Diagnostic> = findings
            .all()
            .iter()
            .filter(|diagnostic| {
                diagnostic.span.start.line <= last && diagnostic.span.end.line >= first
            })
            .collect();
        assert_eq!(
            findings.overlapping(first, last),
            expected,
            "{first} {last}"
        );
    }
}

#[test]
fn a_search_reads_the_findings_of_its_lines_and_not_the_complete_list() {
    let findings = file(100_000);
    let mut found = Vec::new();

    let read = search(
        &findings.list,
        &findings.reach,
        (50_000, 50_039),
        &mut found,
    );

    // The forty lines, the two findings above them that reach down, and the
    // finding of the whole file.
    assert_eq!(found.len(), 42);
    // The entries of the answer, and two paths through a tree of depth 17.
    assert!(read <= found.len() + 4 * 17, "{read} entries read");
}
