use std::{error::Error, fs, time::Duration};

use kvim_embed::{
    BufferStorage, BufferTextOutcome, BufferTextRange, SourceLineRange, SurfaceOwnership, WorktreeEditor, WorktreeEvent, WorktreePresentation,
    WorktreeRecoveryDecision, WorktreeRecoveryStatus, WorktreeShutdown,
};
use kvim_input::Command;
use kvim_path::WorktreeRelativePath;
use ratatui::{buffer::Buffer, layout::Rect};

const STEPS_MAX: usize = 64;

fn main() -> Result<(), Box<dyn Error>> {
    let root = std::env::temp_dir().join(format!(
        "kvim-external-worktree-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("main")
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root)?;
    fs::write(root.join("note.txt"), "hello\n")?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(&root))?;
    assert_eq!(fs::read_to_string(root.join("note.txt"))?, "saved hello\n");
    fs::remove_dir_all(root)?;
    Ok(())
}

async fn run(root: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let area = Rect::new(0, 0, 40, 8);
    // This host asks about recovery records itself, so kvim shows no dialog.
    let mut editor = WorktreeEditor::builder(root, area)
        .presentation(
            WorktreePresentation::standalone().recovery_question(SurfaceOwnership::HostOwned),
        )
        .open()?;
    editor.render(&mut Buffer::empty(area))?;
    editor.open_file(WorktreeRelativePath::new("note.txt")?);
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::ActiveFileChanged { .. })
    })
    .await?;

    // The file is below the large-file threshold, so its text is in memory.
    assert_eq!(editor.buffer_text_state().storage(), BufferStorage::Whole);
    editor.request_buffer_text(BufferTextRange::Lines(SourceLineRange::new(1, 1)?))?;
    let text = editor.take_buffer_text().expect("a whole buffer answers at once");
    match text.into_outcome() {
        BufferTextOutcome::Text(text) => assert_eq!(text, "hello\n"),
        BufferTextOutcome::TooLong { .. } | BufferTextOutcome::Unreadable => {
            return Err("the line of a small file reads".into());
        }
    }

    editor.command(Command::InsertBeforeCursor, None, None, Duration::ZERO)?;
    editor.literal("saved ", Duration::ZERO);
    editor.command(Command::ReturnToNormal, None, None, Duration::ZERO)?;
    editor.render(&mut Buffer::empty(area))?;
    editor.command(Command::SaveBuffer, None, None, Duration::ZERO)?;
    drive_until(&mut editor, |event| {
        matches!(event, WorktreeEvent::FileWritten { .. })
    })
    .await?;

    while let Some(event) = editor.take_event() {
        if let WorktreeEvent::RecoveryCandidate { id, status, .. } = event {
            let decision = match status {
                WorktreeRecoveryStatus::Current
                | WorktreeRecoveryStatus::FileChanged
                | WorktreeRecoveryStatus::FileGone => WorktreeRecoveryDecision::Defer,
            };
            let _ = editor.decide_recovery(&id, decision)?;
        }
    }

    match editor.shutdown(Duration::from_secs(5)).await {
        WorktreeShutdown::Finished { events } => drop(events),
        WorktreeShutdown::Draining(drain) => drop(drain.complete().await),
    }
    Ok(())
}

async fn drive_until(
    editor: &mut WorktreeEditor,
    wanted: impl Fn(&WorktreeEvent) -> bool,
) -> Result<(), Box<dyn Error>> {
    for _ in 0..STEPS_MAX {
        editor.dispatch();
        while let Some(event) = editor.take_event() {
            if wanted(&event) {
                return Ok(());
            }
        }
        let completion = editor.ready().await;
        editor
            .apply(completion, Duration::ZERO)
            .expect("ready returns this editor's completion");
    }
    Err("the bounded drive produced no expected event".into())
}
