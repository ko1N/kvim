//! Tests for the reports of a host.

use std::sync::Arc;

use kvim_path::WorktreeRelativePath;
use kvim_terminal::KeyCode;

use super::*;
use crate::session::test_support::*;
use crate::source_report::SourceChangeRange;

/// Returns the report of `name` with the label `agent` and the ranges.
fn report(name: &str, ranges: &[(usize, usize)]) -> SourceReport {
    SourceReport::new(
        WorktreeRelativePath::new(name).expect("the name is a contained path"),
        Arc::from("agent"),
        ranges
            .iter()
            .map(|(first, last)| SourceChangeRange::new(*first, *last))
            .collect(),
    )
}

/// Returns the incoming runs of the active buffer as `(first, end, sources)`.
fn labelled_runs(session: &Session) -> Vec<(usize, usize, Vec<String>)> {
    session
        .incoming
        .ranges(session.active(), session.buffer().revision().generation())
        .iter()
        .map(|range| {
            let sources = range.sources().into_iter().map(str::to_owned).collect();
            (range.first(), range.end(), sources)
        })
        .collect()
}

fn agent() -> Vec<String> {
    vec!["agent".to_owned()]
}

#[test]
fn a_report_checks_its_file_at_once_and_labels_the_change() {
    let (_directory, path, mut session) =
        opened_file("session-report-label", "main.rs", "a\nb\nc\nd\n");
    std::fs::write(&path, "A\nb\nC\nd\n").expect("the file is writable");
    let _ = session
        .report_source_change(report("main.rs", &[]))
        .expect("the editor runs");
    run_file_request(&mut session);

    assert_eq!(labelled_runs(&session), [(0, 1, agent()), (2, 3, agent())]);
    assert_eq!(
        session.take_source_report_result(),
        Some(SourceReportResult::Labelled)
    );
    let listed = session.listed_changes();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source, "agent");
}

#[test]
fn ranges_that_fit_replace_the_hunks_and_others_keep_them() {
    let (_directory, path, mut session) =
        opened_file("session-report-ranges", "main.rs", "a\nb\nc\nd\n");
    std::fs::write(&path, "A\nb\nc\nd\n").expect("the file is writable");
    let _ = session.report_source_change(report("main.rs", &[(0, 2)]));
    run_file_request(&mut session);
    assert_eq!(labelled_runs(&session), [(0, 3, agent())]);

    std::fs::write(&path, "A\nb\nc\nD\n").expect("the file is writable");
    let _ = session.report_source_change(report("main.rs", &[(4, 9)]));
    run_file_request(&mut session);
    assert_eq!(
        labelled_runs(&session),
        [(0, 4, agent())],
        "the ranges join"
    );
}

#[test]
fn a_report_merges_into_a_buffer_with_unsaved_changes() {
    let (_directory, path, mut session) =
        opened_file("session-report-dirty", "main.rs", "a\nb\nc\nd\n");
    type_keys(&mut session, "Gox");
    press_code(&mut session, KeyCode::Esc);
    std::fs::write(&path, "A\nb\nc\nd\n").expect("the file is writable");
    let _ = session.report_source_change(report("main.rs", &[]));
    run_file_request(&mut session);

    assert_eq!(session.buffer().to_string(), "A\nb\nc\nd\nx\n");
    assert_eq!(labelled_runs(&session), [(0, 1, agent())]);
}

#[test]
fn a_report_of_a_file_without_a_buffer_lists_it_with_its_label() {
    let (directory, _path, mut session) = opened_file("session-report-unloaded", "main.rs", "a\n");
    directory.write("other.rs", "x\n");
    let _ = session.report_source_change(report("other.rs", &[]));

    assert!(
        session.take_file_request().is_none(),
        "no buffer needs a check"
    );
    let listed = session.listed_changes();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].file.path.ends_with("other.rs"));
    assert_eq!(listed[0].source, "agent");
}

#[test]
fn a_check_that_finds_no_change_ends_the_report() {
    let (_directory, _path, mut session) =
        opened_file("session-report-unchanged", "main.rs", "a\n");
    let _ = session.report_source_change(report("main.rs", &[]));
    run_file_request(&mut session);

    assert_eq!(
        session.take_source_report_result(),
        Some(SourceReportResult::Unchanged)
    );
    assert!(session.listed_changes().is_empty());
}
