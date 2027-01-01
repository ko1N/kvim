//! Facade tests for a large file: its state, a text read, and a reported
//! change.

use std::fs;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::time::Duration;

use kvim_input::Command;
use kvim_path::WorktreeRelativePath;
use kvim_settings::EditorSettings;
use ratatui::layout::Rect;

use super::*;
use crate::{ChangeSource, SourceChange, SourceChangeOutcome, SourceChangeResult};

/// The steps of the bounded lifecycle that a test waits for.
const STEPS_MAX: usize = 256;

/// The lines of the large file, of ten bytes each.
const LINES: usize = 400;

fn numbered(lines: std::ops::Range<usize>) -> String {
    lines.map(|line| format!("{line:09}\n")).collect()
}

/// Opens `large.txt` of [`LINES`] lines with a threshold of 1 KiB, and waits
/// for the end of its load.
async fn large_editor(root: &tempfile::TempDir) -> WorktreeEditor {
    fs::write(root.path().join("large.txt"), numbered(0..LINES)).unwrap();
    let mut settings = EditorSettings::default();
    settings.files.large_file_bytes = 1024;
    let mut editor = WorktreeEditor::builder(root.path(), Rect::new(0, 0, 40, 6))
        .settings(settings)
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("large.txt").unwrap());
    drive(&mut editor, |editor| {
        matches!(
            editor.buffer_text_state().storage(),
            BufferStorage::Large {
                load: BufferLoad::Complete,
                ..
            }
        )
        .then_some(())
    })
    .await;
    editor
}

/// Applies completions until `found` returns a value.
async fn drive<T>(
    editor: &mut WorktreeEditor,
    mut found: impl FnMut(&mut WorktreeEditor) -> Option<T>,
) -> T {
    for _ in 0..STEPS_MAX {
        let _ = editor.dispatch();
        if let Some(value) = found(editor) {
            return value;
        }
        let completion = editor.ready().await;
        editor.apply(completion, Duration::ZERO).unwrap();
    }
    panic!("the bounded lifecycle did not reach the wanted state");
}

#[tokio::test]
async fn a_large_file_reports_its_state_and_refuses_its_whole_text() {
    let root = tempfile::tempdir().unwrap();
    let mut editor = large_editor(&root).await;

    let state = editor.buffer_text_state();
    assert!(state.is_large());
    assert_eq!(
        state.storage(),
        BufferStorage::Large {
            load: BufferLoad::Complete,
            read_only: false
        }
    );
    assert_eq!(state.bytes(), LINES as u64 * 10);
    assert_eq!(
        state.services(),
        WholeTextServices::AboveThreshold {
            threshold_bytes: 1024
        }
    );
    assert_eq!(
        editor.request_buffer_text(BufferTextRange::Whole),
        Err(BufferTextRefusal::Large {
            bytes: LINES as u64 * 10,
            threshold_bytes: 1024
        })
    );
    let beyond = u32::try_from(LINES).unwrap() + 2;
    assert!(matches!(
        editor.request_buffer_text(BufferTextRange::Lines(
            SourceLineRange::new(beyond, beyond).unwrap()
        )),
        Err(BufferTextRefusal::Lines { .. })
    ));

    // The last lines are far from the window, so a worker reads them.
    let last = u32::try_from(LINES).unwrap();
    let request = editor
        .request_buffer_text(BufferTextRange::Lines(
            SourceLineRange::new(last - 1, last).unwrap(),
        ))
        .unwrap();
    let text = drive(&mut editor, WorktreeEditor::take_buffer_text).await;
    assert_eq!(text.request(), request);
    assert_eq!(
        text.into_outcome(),
        BufferTextOutcome::Text(numbered(LINES - 2..LINES))
    );

    // A range above the threshold names its size and reads no text.
    let _request = editor
        .request_buffer_text(BufferTextRange::Lines(
            SourceLineRange::new(1, last).unwrap(),
        ))
        .unwrap();
    let text = drive(&mut editor, WorktreeEditor::take_buffer_text).await;
    assert_eq!(
        text.outcome(),
        &BufferTextOutcome::TooLong {
            bytes: LINES as u64 * 10,
            threshold_bytes: 1024
        }
    );
    let _ = editor.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn a_reported_growth_of_a_large_file_takes_the_label() {
    let root = tempfile::tempdir().unwrap();
    let mut editor = large_editor(&root).await;
    let path = WorktreeRelativePath::new("large.txt").unwrap();

    OpenOptions::new()
        .append(true)
        .open(root.path().join("large.txt"))
        .unwrap()
        .write_all(numbered(LINES..LINES + 3).as_bytes())
        .unwrap();
    // The ranges of the host are ignored: the growth names the new lines.
    let change = SourceChange::new(path.clone(), ChangeSource::new("agent").unwrap())
        .with_ranges(vec![SourceLineRange::new(1, 1).unwrap()]);
    assert_eq!(
        editor.report_source_change(change),
        Ok(SourceChangeOutcome::Checking)
    );
    let result = drive(&mut editor, WorktreeEditor::take_source_change_result).await;
    assert_eq!(result, SourceChangeResult::Labelled);
    assert_eq!(editor.buffer_text_state().bytes(), (LINES as u64 + 3) * 10);

    // A replaced file opens again, and no change takes the label.
    fs::remove_file(root.path().join("large.txt")).unwrap();
    fs::write(root.path().join("large.txt"), numbered(0..LINES / 2)).unwrap();
    let change = SourceChange::new(path, ChangeSource::new("agent").unwrap());
    assert_eq!(
        editor.report_source_change(change),
        Ok(SourceChangeOutcome::Checking)
    );
    let result = drive(&mut editor, WorktreeEditor::take_source_change_result).await;
    assert_eq!(result, SourceChangeResult::Reloaded);
    let _ = editor.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn a_whole_file_reads_its_lines_at_once() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("small.txt"), "one\ntwo\nthree\n").unwrap();
    let mut editor = WorktreeEditor::builder(root.path(), Rect::new(0, 0, 40, 6))
        .open()
        .unwrap();
    editor.open_file(WorktreeRelativePath::new("small.txt").unwrap());
    drive(&mut editor, |editor| editor.status().path().map(|_| ())).await;

    assert_eq!(editor.buffer_text_state().storage(), BufferStorage::Whole);
    let _request = editor
        .request_buffer_text(BufferTextRange::Lines(SourceLineRange::new(2, 3).unwrap()))
        .unwrap();
    assert_eq!(
        editor.take_buffer_text().map(BufferText::into_outcome),
        Some(BufferTextOutcome::Text("two\nthree\n".to_owned()))
    );
    // The text is the one of the request, not of a later edit.
    let request = editor.request_buffer_text(BufferTextRange::Whole).unwrap();
    editor
        .command(Command::DeleteLine, None, None, Duration::ZERO)
        .unwrap();
    let text = editor.take_buffer_text().unwrap();
    assert_eq!(text.request(), request);
    assert_eq!(
        text.into_outcome(),
        BufferTextOutcome::Text("one\ntwo\nthree\n".to_owned())
    );
    let _ = editor.shutdown(Duration::from_secs(5)).await;
}
