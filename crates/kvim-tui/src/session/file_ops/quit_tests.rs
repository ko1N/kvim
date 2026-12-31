//! Tests for what a quit during a save needs to know. They build no session.

use std::path::Path;

use kvim_core::{BufferBytesMax, CharRange, EditTransaction, TextBuffer, TextChange};
use kvim_path::WorktreeRelativePath;
use kvim_workspace::temp::TempDir;
use kvim_workspace::{FileBuffer, FilePath, SaveIntent, load};

use super::*;
use crate::session::file_ops::save::FormatBeforeSave;
use crate::session::test_unit::env;

/// Opens one file of the workspace as the first buffer of a buffer list.
fn open(env: &Env, directory: &Path, name: &str) -> (Buffers, BufferId) {
    std::fs::write(directory.join(name), "disk\n").expect("the test writes the file");
    let loaded = load(
        &env.root,
        &WorktreeRelativePath::new(name).expect("the name is relative"),
        &env.settings.files,
    )
    .expect("the file loads");
    let text = TextBuffer::from_text(
        &loaded.text,
        BufferBytesMax::new(env.settings.files.max_file_bytes).expect("the bound is valid"),
    )
    .expect("the text fits");
    Buffers::new(FileBuffer::loaded(text, loaded.target, loaded.identity))
}

/// Marks one buffer modified.
fn modify(buffers: &mut Buffers, buffer: BufferId) {
    let file = buffers.get_mut(buffer).expect("the buffer is loaded");
    let start = file.text().char_position(0).expect("zero is a position");
    let end = file
        .text()
        .char_position(file.text().len_chars())
        .expect("the length is a position");
    let range = CharRange::new(start, end).expect("the range ascends");
    file.text_mut()
        .apply(EditTransaction::single(
            start,
            TextChange::replace(range, "edited\n".to_owned()),
        ))
        .expect("the change fits");
}

/// The goal of a save to one named path of the workspace.
fn path_goal(name: &str) -> SaveGoal {
    SaveGoal::Path {
        path: FilePath::Contained(WorktreeRelativePath::new(name).expect("relative")),
        typed: name.into(),
        intent: SaveIntent::Checked,
        formatted: true,
    }
}

fn own_goal() -> SaveGoal {
    SaveGoal::Own(SaveIntent::Checked)
}

#[test]
fn a_save_names_the_file_that_it_writes() {
    let directory = TempDir::new("quit-unit-name");
    let env = env(&directory.path);
    let (buffers, id) = open(&env, &directory.path, "main.rs");

    assert_eq!(saved_name(&buffers, id, &own_goal()), "main.rs");
    assert_eq!(saved_name(&buffers, id, &path_goal("copy.rs")), "copy.rs");
}

#[test]
fn a_save_to_another_path_writes_no_own_file_and_names_that_path() {
    let directory = TempDir::new("quit-unit-path");
    let env = env(&directory.path);
    let (buffers, id) = open(&env, &directory.path, "main.rs");

    assert!(writes_own_file(&buffers, &env, id, &own_goal()));
    assert!(writes_own_file(&buffers, &env, id, &path_goal("main.rs")));
    assert!(!writes_own_file(&buffers, &env, id, &path_goal("copy.rs")));

    assert_eq!(other_path(&buffers, &env, id, &own_goal()), None);
    assert_eq!(other_path(&buffers, &env, id, &path_goal("main.rs")), None);
    assert_eq!(
        other_path(&buffers, &env, id, &path_goal("copy.rs")),
        Some(env.root.as_path().join("copy.rs"))
    );
    let step = SaveStep::Write(FormatBeforeSave::Silent, path_goal("copy.rs"));
    assert!(step_path(&buffers, &env, id, &step).is_some());
    assert_eq!(
        step_path(&buffers, &env, id, &SaveStep::Format(SaveIntent::Checked)),
        None
    );
}

#[test]
fn a_quit_means_to_save_the_buffers_of_the_waiting_writes() {
    let directory = TempDir::new("quit-unit-waiting");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs");
    modify(&mut buffers, id);
    let mut files = FileOps::default();
    assert!(files.buffers_of_the_quit(&buffers, &env).is_empty());

    // A write to another path saves no file of this buffer.
    files.wait_write(WaitingWrite::Buffer {
        buffer: id,
        step: SaveStep::Write(FormatBeforeSave::Silent, path_goal("copy.rs")),
        run: None,
    });
    assert!(files.buffers_of_the_quit(&buffers, &env).is_empty());

    // A write of its own file does.
    files.wait_write(WaitingWrite::Buffer {
        buffer: id,
        step: SaveStep::Write(FormatBeforeSave::Silent, own_goal()),
        run: None,
    });
    assert_eq!(
        files.buffers_of_the_quit(&buffers, &env),
        BTreeSet::from([id])
    );
}

#[test]
fn a_write_of_every_buffer_means_to_save_each_modified_named_buffer() {
    let directory = TempDir::new("quit-unit-all");
    let env = env(&directory.path);
    let (mut buffers, id) = open(&env, &directory.path, "main.rs");
    let mut files = FileOps::default();
    files.wait_write(WaitingWrite::All {
        intent: SaveIntent::Checked,
        end: crate::session::file_ops::save::RunEnd::Stay,
    });
    assert!(
        files.buffers_of_the_quit(&buffers, &env).is_empty(),
        "no buffer is modified"
    );

    modify(&mut buffers, id);
    assert_eq!(
        files.buffers_of_the_quit(&buffers, &env),
        BTreeSet::from([id])
    );
}
