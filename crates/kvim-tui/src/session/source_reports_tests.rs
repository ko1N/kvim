use super::*;

fn path() -> PathBuf {
    PathBuf::from("/root/a.rs")
}

#[test]
fn a_check_before_the_report_leaves_it_waiting() {
    let mut reports = SourceReports::default();
    reports.note(path(), Arc::from("agent"), Vec::new());
    reports.settle(&path(), SourceReportResult::Unchanged);
    assert_eq!(reports.label(&path()), Some("agent"));
    assert_eq!(reports.take_result(), None);
    reports.checks_started();
    reports.settle(&path(), SourceReportResult::Unchanged);
    assert_eq!(reports.label(&path()), None);
    assert_eq!(reports.take_result(), Some(SourceReportResult::Unchanged));
}

#[test]
fn a_newer_report_replaces_the_older_one_and_a_change_takes_it() {
    let mut reports = SourceReports::default();
    reports.note(path(), Arc::from("first"), Vec::new());
    reports.note(
        path(),
        Arc::from("second"),
        vec![SourceChangeRange::new(1, 2)],
    );
    let taken = reports.take(&path()).expect("a report waits");
    assert_eq!(&*taken.label, "second");
    assert_eq!(taken.ranges, vec![SourceChangeRange::new(1, 2)]);
    assert_eq!(reports.take(&path()), None);
    assert_eq!(reports.take_result(), Some(SourceReportResult::Labelled));
}
