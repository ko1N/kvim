use kvim_language::{DiagnosticSeverity, SourceSpan};

use super::*;

/// One finding that covers the lines from `first` to `last`.
fn finding(first: u32, last: u32) -> Finding {
    Finding {
        diagnostic: Diagnostic {
            span: SourceSpan {
                start: DocumentPosition::new(first, 0),
                end: DocumentPosition::new(last, 1),
            },
            severity: DiagnosticSeverity::Error,
            message: format!("{first} to {last}"),
            source: "server".to_owned(),
        },
        text: MarkedText::Held,
    }
}

/// One finding on each line, and one that spans the whole file, which starts
/// first and therefore defeats a search by start lines alone.
fn file(lines: u32) -> FindingIndex {
    let mut list = vec![finding(0, lines)];
    list.extend((0..lines).map(|line| finding(line, line + line % 3)));
    list.sort_by_key(|finding| finding.diagnostic.span.start);
    FindingIndex::new(list)
}

#[test]
fn a_range_of_lines_finds_every_finding_that_covers_it() {
    let findings = file(200);
    for (first, last) in [(0, 0), (1, 3), (57, 90), (199, 199), (200, 400), (500, 600)] {
        let expected: Vec<&Finding> = findings
            .all()
            .iter()
            .filter(|finding| {
                let span = finding.diagnostic.span;
                span.start.line <= last && span.end.line >= first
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

#[test]
fn a_jump_passes_a_finding_whose_text_the_user_removed() {
    let mut list = vec![finding(1, 1), finding(3, 3), finding(5, 5)];
    list[1].text = MarkedText::Removed;
    let findings = FindingIndex::new(list);
    let at = |line| DocumentPosition::new(line, 0);

    assert_eq!(findings.jump(at(1), DiagnosticJump::Next), Some(at(5)));
    assert_eq!(findings.jump(at(5), DiagnosticJump::Previous), Some(at(1)));
    // The jump wraps over the removed finding as well.
    assert_eq!(findings.jump(at(5), DiagnosticJump::Next), Some(at(1)));
    // The float and the count still hold the finding, as in Neovim.
    assert_eq!(findings.at(at(3)).len(), 1);
    assert_eq!(findings.summary().errors, 3);

    let mut only = vec![finding(2, 2)];
    only[0].text = MarkedText::Removed;
    let findings = FindingIndex::new(only);
    assert_eq!(findings.jump(at(0), DiagnosticJump::Next), None);
}
