//! Names one outside change, so the editor labels its incoming lines.
//!
//! Run with:
//!
//! ```text
//! cargo run -p kvim-embed --example report_source_change --features worktree
//! ```

use std::env;
use std::process;
use std::{error::Error, fs, time::Duration};

use kvim_embed::{
    ChangeSource, SourceChange, SourceChangeOutcome, SourceChangeResult, SourceLineRange,
    WorktreeEditor,
};
use kvim_path::WorktreeRelativePath;
use ratatui::{buffer::Buffer, layout::Rect};

/// The steps of the bounded lifecycle that the example waits for.
const STEPS_MAX: usize = 64;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let root = env::temp_dir().join(format!("kvim-source-change-{}", process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    fs::write(root.join("sample.rs"), "fn before() {}\nfn after() {}\n")?;

    let mut editor = WorktreeEditor::builder(&root, Rect::new(0, 0, 48, 8)).open()?;
    editor.open_file(WorktreeRelativePath::new("sample.rs")?);
    for _ in 0..STEPS_MAX {
        let _ = editor.dispatch();
        if editor.status().path().is_some() {
            break;
        }
        let completion = editor.ready().await;
        let _ = editor.apply(completion, Duration::ZERO)?;
    }

    // The agent of the host writes the file and names the change.
    fs::write(root.join("sample.rs"), "fn before() {}\nfn changed() {}\n")?;
    let change = SourceChange::new(
        WorktreeRelativePath::new("sample.rs")?,
        ChangeSource::new("agent")?,
    )
    .with_ranges(vec![SourceLineRange::new(2, 2)?]);
    assert_eq!(
        editor.report_source_change(change)?,
        SourceChangeOutcome::Checking
    );
    let mut result = None;
    for _ in 0..STEPS_MAX {
        let _ = editor.dispatch();
        result = editor.take_source_change_result();
        if result.is_some() {
            break;
        }
        let completion = editor.ready().await;
        let _ = editor.apply(completion, Duration::ZERO)?;
    }
    assert_eq!(result, Some(SourceChangeResult::Labelled));

    let mut cells = Buffer::empty(Rect::new(0, 0, 48, 8));
    let _ = editor.render(&mut cells)?;

    let _ = editor.shutdown(Duration::from_secs(5)).await;
    fs::remove_dir_all(root)?;
    Ok(())
}
