//! Opens a large file, edits it, and saves it as a stream.
//!
//! This is the save of a large buffer. The open returns the text over the
//! paged storage and the open file. [`SaveRequest`] carries a snapshot of the
//! text and a [`LargeSave`], and the worker writes the pieces into a staged
//! file and renames it. [`FileBuffer::apply_large_save`] then makes the buffer
//! read the new file, and an undo still reads the old one. Every request here
//! blocks, so the editor runs each one on a worker.
//!
//! Run it with `cargo run -p kvim-workspace --example save_large_file`.

use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process;
use std::sync::Arc;

use kvim_core::{EditTransaction, PAGE_BYTES, TextChange, VisibleText};
use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_settings::FileSettings;
use kvim_workspace::{
    BufferId, DurableOutcome, FileBuffer, FilePath, FileRequest, FileResult, LargeSave,
    LoadProgress, OpenRequest, RecoveryLookup, SaveIntent, SaveRequest, WriteNotice,
};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = env::temp_dir().join(format!("kvim-example-save-{}", process::id()));
    fs::create_dir_all(&directory)?;
    let result = run(&directory);
    fs::remove_dir_all(&directory)?;
    result
}

fn run(directory: &Path) -> Result<(), Box<dyn Error>> {
    let old = "one line of a long log\n".repeat(2 * PAGE_BYTES / 23);
    fs::write(directory.join("long.log"), &old)?;
    // The example lowers the threshold, so its small file opens as a large one.
    let files = FileSettings {
        large_file_bytes: 1024,
        ..FileSettings::default()
    };
    let opened = FileRequest::Open(OpenRequest {
        root: Arc::new(WorktreeRoot::open(directory)?),
        path: FilePath::Contained(WorktreeRelativePath::new("long.log")?),
        files,
        state_directory: None,
        recovery: RecoveryLookup::Skip,
        progress: LoadProgress::default(),
    })
    .run();
    let FileResult::Opened { outcome, .. } = opened else {
        return Err("an open request returns an open result".into());
    };
    let opened = outcome?;
    let large = opened.large.ok_or("the file is above the threshold")?;
    let mut buffer = FileBuffer::loaded(opened.text, opened.target, opened.identity);

    // The first pages are resident, so the edit needs no worker.
    let start = buffer.text().char_position(0)?;
    buffer.text_mut().apply(EditTransaction::single(
        start,
        TextChange::insert(start, "# header\n"),
    ))?;

    // The request names the open file of the pieces and the lines of the view.
    let progress = LoadProgress::default();
    let revision = buffer.text().revision();
    let saved = FileRequest::Save(SaveRequest {
        buffer: BufferId::new(1),
        target: buffer.target().ok_or("the buffer has a file")?.clone(),
        content: String::new(),
        revision,
        expected: buffer.identity(),
        intent: SaveIntent::Checked,
        snapshot: buffer.text().clone(),
        large: Some(LargeSave {
            file: Arc::clone(&large.file),
            view: vec![VisibleText {
                lines: 0..24,
                columns: 0..80,
            }],
            progress: progress.clone(),
        }),
        files,
        state_directory: None,
        notice: WriteNotice::default(),
    })
    .run();
    let FileResult::Saved { outcome, .. } = saved else {
        return Err("a save request returns a save result".into());
    };
    let DurableOutcome::Committed(saved) = outcome else {
        return Err("the save commits".into());
    };
    assert_eq!(progress.percent(), Some(100));
    assert_eq!(
        fs::read_to_string(directory.join("long.log"))?,
        format!("# header\n{old}")
    );
    println!("wrote {} bytes in {} lines", saved.bytes, saved.lines);

    // The buffer reads the new file, and the view is resident at once.
    let new = saved.large.ok_or("a large save returns its file")?;
    buffer.apply_large_save(saved.target, saved.identity, revision, &new);
    assert!(!buffer.is_modified());
    let first = buffer.text().line_index(0)?;
    assert_eq!(buffer.text().line_text(first)?, "# header");

    // The undo step reads the old file, which `large.file` keeps open.
    assert!(buffer.text_mut().undo().is_some());
    assert_eq!(buffer.text().line_text(first)?, "one line of a long log");
    Ok(())
}
