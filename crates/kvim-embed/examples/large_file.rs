//! Opens a file above the large-file threshold, follows its load, and reads a
//! line range of it.
//!
//! Run with:
//!
//! ```text
//! cargo run -p kvim-embed --example large_file --features worktree
//! ```

use std::env;
use std::process;
use std::{error::Error, fs, time::Duration};

use kvim_embed::{
    BufferLoad, BufferStorage, BufferTextOutcome, BufferTextRange, BufferTextRefusal,
    SourceLineRange, WholeTextServices, WorktreeEditor,
};
use kvim_path::WorktreeRelativePath;
use kvim_settings::EditorSettings;
use ratatui::{buffer::Buffer, layout::Rect};

/// The steps of the bounded lifecycle that the example waits for.
const STEPS_MAX: usize = 256;

/// The lines of the file, of ten bytes each.
const LINES: u32 = 1_000;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let root = env::temp_dir().join(format!("kvim-large-file-{}", process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    let text: String = (0..LINES).map(|line| format!("{line:09}\n")).collect();
    fs::write(root.join("log.txt"), text)?;

    // The example lowers the threshold, so a small file opens as a large file.
    let mut settings = EditorSettings::default();
    settings.files.large_file_bytes = 4096;
    let area = Rect::new(0, 0, 48, 8);
    let mut editor = WorktreeEditor::builder(&root, area)
        .settings(settings)
        .open()?;
    editor.open_file(WorktreeRelativePath::new("log.txt")?);

    // The buffer shows at once. The load reports the read bytes until its end.
    let mut loaded = false;
    for _ in 0..STEPS_MAX {
        let _ = editor.dispatch();
        match editor.buffer_text_state().storage() {
            BufferStorage::Large {
                load:
                    BufferLoad::Running {
                        read_bytes,
                        total_bytes,
                    },
                ..
            } => println!("loading: {read_bytes} of {total_bytes} bytes"),
            BufferStorage::Large {
                load: BufferLoad::Complete,
                ..
            } => {
                loaded = true;
                break;
            }
            // The load stopped early, or the open did not end yet.
            BufferStorage::Large {
                load: BufferLoad::Stopped,
                ..
            }
            | BufferStorage::Whole => {}
        }
        let completion = editor.ready().await;
        let _ = editor.apply(completion, Duration::ZERO)?;
    }
    assert!(loaded, "the load of the file ends");

    let state = editor.buffer_text_state();
    assert_eq!(state.bytes(), u64::from(LINES) * 10);
    // No language server, formatter, commit marks, or merge runs above the threshold.
    assert_eq!(
        state.services(),
        WholeTextServices::AboveThreshold {
            threshold_bytes: 4096
        }
    );

    // The editor never holds the whole text, so that read is a typed refusal.
    assert!(matches!(
        editor.request_buffer_text(BufferTextRange::Whole),
        Err(BufferTextRefusal::Large { .. })
    ));

    // A line range reads its pages on a worker.
    let lines = SourceLineRange::new(LINES - 1, LINES)?;
    let request = editor.request_buffer_text(BufferTextRange::Lines(lines))?;
    let mut text = None;
    for _ in 0..STEPS_MAX {
        let _ = editor.dispatch();
        text = editor.take_buffer_text();
        if text.is_some() {
            break;
        }
        let completion = editor.ready().await;
        let _ = editor.apply(completion, Duration::ZERO)?;
    }
    let text = text.expect("the read ends");
    assert_eq!(text.request(), request);
    match text.into_outcome() {
        BufferTextOutcome::Text(text) => assert_eq!(text, "000000998\n000000999\n"),
        BufferTextOutcome::TooLong { bytes, .. } => panic!("two lines hold {bytes} bytes"),
        BufferTextOutcome::Unreadable => panic!("the file is readable"),
    }

    let mut cells = Buffer::empty(area);
    let _ = editor.render(&mut cells)?;

    let _ = editor.shutdown(Duration::from_secs(5)).await;
    fs::remove_dir_all(root)?;
    Ok(())
}
