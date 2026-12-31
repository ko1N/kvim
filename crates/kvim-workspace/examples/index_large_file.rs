//! Indexes a large file, reads one page, and keeps the index for the next open.
//!
//! This is the file side of a large buffer. [`IndexRequest`] reads the file in
//! order and reports the page summaries in batches. [`PageRequest`] reads
//! pages with positioned reads and checks each one against the index.
//! [`write_page_index`] stores the index, and [`read_page_index`] returns it at
//! the next open of the unchanged file, so that open runs no pass. Every call
//! here blocks, so the editor runs each one on a worker.
//!
//! Run it with `cargo run -p kvim-workspace --example index_large_file`.

use std::env;
use std::error::Error;
use std::fs;
use std::ops::ControlFlow;
use std::path::Path;
use std::process;
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use kvim_core::{BufferGeneration, BufferRevision, PAGE_BYTES, PageIndex, PageNumber};
use kvim_workspace::{
    BufferId, IndexOutcome, IndexRequest, PageRequest, PageWant, PagedFile, page_index_path,
    read_page_index, write_page_index,
};
use tokio_util::sync::CancellationToken;

fn main() -> Result<(), Box<dyn Error>> {
    let directory = env::temp_dir().join(format!("kvim-example-index-{}", process::id()));
    fs::create_dir_all(&directory)?;
    let result = run(&directory);
    fs::remove_dir_all(&directory)?;
    result
}

fn run(directory: &Path) -> Result<(), Box<dyn Error>> {
    let text = "one line of a long log\n".repeat(3 * PAGE_BYTES / 23);
    fs::write(directory.join("long.log"), &text)?;
    let root = Dir::open_ambient_dir(directory, ambient_authority())?;
    let (file, identity) = PagedFile::open(&root, Path::new("long.log"))?;
    let file = Arc::new(file);

    // The pass names its buffer and generation, and the token can stop it.
    let request = IndexRequest {
        buffer: BufferId::new(1),
        generation: BufferGeneration::default(),
        file: Arc::clone(&file),
        first: PageNumber::new(0),
    };
    let mut index = PageIndex::new();
    let end = request.run(&CancellationToken::new(), |batch| {
        println!("loaded {} of {} bytes", batch.read_bytes, batch.total_bytes);
        match index.extend(batch.first, batch.summaries) {
            Ok(()) => ControlFlow::Continue(()),
            Err(_) => ControlFlow::Break(()),
        }
    });
    assert_eq!(end.outcome, IndexOutcome::Complete { identity });
    println!(
        "{} pages, {} lines",
        index.page_count(),
        index.line_breaks()
    );

    // A window asks for the pages of its rows.
    let read = PageRequest {
        buffer: BufferId::new(1),
        revision: BufferRevision::default(),
        node: identity.node,
        file: Arc::clone(&file),
        pages: PageWant::of(&index, PageNumber::new(1))
            .into_iter()
            .collect(),
    }
    .run(&CancellationToken::new());
    assert_eq!(read.failure, None);
    assert_eq!(
        &read.pages[0].1[..],
        &text.as_bytes()[PAGE_BYTES..2 * PAGE_BYTES]
    );

    // The next open of the unchanged file takes the stored index.
    let stored = page_index_path(&directory.join("state"), &directory.join("long.log"));
    write_page_index(&stored, &identity, &index)?;
    assert_eq!(read_page_index(&stored, &file), Some(index));
    Ok(())
}
