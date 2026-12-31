//! Tests for the types of a save. They build no session.

use super::*;

/// One run over the named buffers.
fn run(buffers: &[u32], unnamed: usize) -> SaveAllRun {
    SaveAllRun::new(
        buffers.iter().map(|id| BufferId::new(*id)).collect(),
        unnamed,
        SaveIntent::Checked,
        RunEnd::Stay,
    )
}

#[test]
fn a_run_that_wrote_nothing_and_skipped_nothing_has_nothing_to_say() {
    let run = run(&[1], 0);
    assert_eq!(run.report(), None);
    assert!(!run.is_incomplete());
}

#[test]
fn a_run_names_the_buffers_that_it_wrote() {
    let mut run = run(&[], 0);
    run.written = 1;
    assert_eq!(run.report().as_deref(), Some("1 buffer written"));
    run.written = 3;
    assert_eq!(run.report().as_deref(), Some("3 buffers written"));
}

#[test]
fn a_run_names_its_first_failure_and_counts_the_later_ones() {
    let mut run = run(&[], 0);
    run.written = 2;
    run.record_failure("cannot save a.txt: the file is read-only");
    assert!(run.is_incomplete());
    assert_eq!(
        run.report().as_deref(),
        Some("2 buffers written; cannot save a.txt: the file is read-only")
    );

    run.record_failure("cannot save b.txt: the file is read-only");
    assert_eq!(
        run.report().as_deref(),
        Some(
            "2 buffers written; cannot save a.txt: the file is read-only; 1 more buffer not saved"
        )
    );

    run.record_failure("cannot save c.txt: the file is read-only");
    assert!(
        run.report()
            .is_some_and(|report| report.ends_with("; 2 more buffers not saved"))
    );
}

#[test]
fn a_run_names_the_buffers_without_a_file_name() {
    let one = run(&[], 1);
    assert!(one.is_incomplete());
    assert_eq!(one.report().as_deref(), Some("1 buffer holds no file name"));
    assert_eq!(
        run(&[], 2).report().as_deref(),
        Some("2 buffers hold no file name")
    );
}

#[test]
fn the_format_state_names_its_reason_and_its_level() {
    assert_eq!(FormatBeforeSave::Silent.reason(), None);
    assert_eq!(FormatBeforeSave::Silent.level(), MessageLevel::Info);
    assert_eq!(
        FormatBeforeSave::NotInstalled.reason().as_deref(),
        Some(FORMATTER_MISSING_NOTE)
    );
    assert_eq!(FormatBeforeSave::NotInstalled.level(), MessageLevel::Info);
    assert_eq!(
        FormatBeforeSave::Stopped.reason().as_deref(),
        Some(FORMATTER_STOPPED_NOTE)
    );
    assert_eq!(FormatBeforeSave::Stopped.level(), MessageLevel::Info);
}

#[test]
fn a_failed_formatter_warns_and_an_obsolete_answer_stays_silent() {
    assert_eq!(
        FormatBeforeSave::of(FormatterFailure::NotInstalled),
        FormatBeforeSave::NotInstalled
    );
    assert_eq!(
        FormatBeforeSave::of(FormatterFailure::Obsolete),
        FormatBeforeSave::Silent
    );
    let fault = FormatterFault::NotUtf8;
    let failed = FormatBeforeSave::of(FormatterFailure::Failed(fault));
    assert_eq!(failed.level(), MessageLevel::Warning);
    assert!(
        failed
            .reason()
            .is_some_and(|reason| reason.starts_with(FORMATTER_FAILED_NOTE))
    );
}
