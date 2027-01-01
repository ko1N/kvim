//! The index pass, the page service, and the page cache against real files.
#![allow(clippy::absolute_paths, missing_docs)]

use std::fs;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use kvim_core::{
    BufferGeneration, BufferRevision, FileOffset, LineEnding, MemoryPages, NotResident, PAGE_BYTES,
    PageIndex, PageNumber, PageSource, PageSummary, PagedText,
};
use kvim_workspace::temp::TempDir;
use kvim_workspace::{
    BufferId, FileIdentity, INDEX_BATCH_PAGES, IndexBatch, IndexOutcome, IndexRequest,
    PAGE_CACHE_BYTES, PageReadError, PageRequest, PageWant, PagedFile, ResidentPages, WorkerPages,
    page_checksum,
};
use tokio_util::sync::CancellationToken;

const NAME: &str = "large.log";

/// Text whose pages split characters: each line holds characters of two,
/// three, and four bytes, and its length shares no factor with the page.
fn text_of(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let mut line = 0;
    while text.len() < bytes {
        text.push_str(&format!("line {line} \u{e9}\u{20ac}\u{1f600} text\r\n"));
        line += 1;
    }
    text
}

fn open(directory: &TempDir) -> (Arc<PagedFile>, FileIdentity) {
    let root = Dir::open_ambient_dir(&directory.path, ambient_authority()).unwrap();
    let (file, identity) = PagedFile::open(&root, Path::new(NAME)).unwrap();
    (Arc::new(file), identity)
}

fn request(file: &Arc<PagedFile>, first: u64) -> IndexRequest {
    IndexRequest {
        buffer: BufferId::new(7),
        generation: BufferGeneration::from_number(2),
        file: Arc::clone(file),
        first: PageNumber::new(first),
    }
}

/// Runs a complete pass into `index` and returns its outcome and batches.
fn pass(file: &Arc<PagedFile>, index: &mut PageIndex) -> (IndexOutcome, Vec<IndexBatch>) {
    let mut batches = Vec::new();
    let first = if index.len_bytes().get().is_multiple_of(PAGE_BYTES as u64) {
        index.page_count()
    } else {
        index.page_count() - 1
    };
    let end = request(file, first).run(&CancellationToken::new(), |batch| {
        index
            .extend(batch.first, batch.summaries.iter().copied())
            .expect("the batches continue the index");
        batches.push(batch);
        ControlFlow::Continue(())
    });
    assert_eq!(end.buffer, BufferId::new(7));
    assert_eq!(end.generation, BufferGeneration::from_number(2));
    (end.outcome, batches)
}

/// The index that a scan of the bytes in memory gives.
fn expected_index(bytes: &[u8]) -> PageIndex {
    let mut index = PageIndex::new();
    let summaries = bytes
        .chunks(PAGE_BYTES)
        .map(|page| PageSummary::scan(page, page_checksum(page)));
    index.extend(PageNumber::new(0), summaries).unwrap();
    index
}

fn page_request(file: &Arc<PagedFile>, index: &PageIndex, pages: &[u64]) -> PageRequest {
    PageRequest {
        buffer: BufferId::new(7),
        revision: BufferRevision::default(),
        node: file.node(),
        file: Arc::clone(file),
        pages: pages
            .iter()
            .map(|page| PageWant::of(index, PageNumber::new(*page)).expect("the page exists"))
            .collect(),
    }
}

#[test]
fn the_pass_builds_the_index_of_the_file_in_batches() {
    let directory = TempDir::new("paged-pass");
    let text = text_of(INDEX_BATCH_PAGES * PAGE_BYTES + 3 * PAGE_BYTES / 2);
    directory.write(NAME, &text);
    let (file, identity) = open(&directory);

    let mut index = PageIndex::new();
    let (outcome, batches) = pass(&file, &mut index);
    assert_eq!(outcome, IndexOutcome::Complete { identity });
    assert_eq!(index, expected_index(text.as_bytes()));
    let edges = (PAGE_BYTES..text.len()).step_by(PAGE_BYTES);
    assert!(edges.clone().any(|edge| !text.is_char_boundary(edge)));
    assert!(
        edges
            .clone()
            .any(|edge| &text.as_bytes()[edge - 1..=edge] == b"\r\n")
    );

    // The batches report the load state in file order.
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].summaries.len(), INDEX_BATCH_PAGES);
    assert_eq!(
        batches[0].read_bytes,
        (INDEX_BATCH_PAGES * PAGE_BYTES) as u64
    );
    assert_eq!(batches[1].first.get(), INDEX_BATCH_PAGES as u64);
    assert_eq!(batches[1].read_bytes, text.len() as u64);
    assert!(
        batches
            .iter()
            .all(|batch| batch.total_bytes == text.len() as u64)
    );

    // A worker reads the text of the file through the index.
    let pages = WorkerPages::new(
        Arc::clone(&file),
        index.clone(),
        None,
        CancellationToken::new(),
    );
    let pages = Arc::new(pages);
    let mut paged = PagedText::new(index, Arc::clone(&pages) as _, LineEnding::Crlf);
    paged.finish_load();
    let last = paged.line_index(paged.line_count() - 1).unwrap();
    let expected = text.lines().next_back().unwrap();
    assert_eq!(paged.line_text(last).as_deref(), Ok(expected));
    assert_eq!(pages.failure(), None);
}

#[test]
fn a_cancelled_pass_and_a_lost_receiver_end_the_pass() {
    let directory = TempDir::new("paged-cancel");
    directory.write(NAME, &text_of(INDEX_BATCH_PAGES * PAGE_BYTES + PAGE_BYTES));
    let (file, _) = open(&directory);

    let cancellation = CancellationToken::new();
    let mut batches = 0;
    let end = request(&file, 0).run(&cancellation, |_| {
        batches += 1;
        cancellation.cancel();
        ControlFlow::Continue(())
    });
    assert_eq!((end.outcome, batches), (IndexOutcome::Cancelled, 1));

    let end = request(&file, 0).run(&CancellationToken::new(), |_| ControlFlow::Break(()));
    assert_eq!(end.outcome, IndexOutcome::Cancelled);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let end = request(&file, 0).run(&cancelled, |_| panic!("a cancelled pass reads no page"));
    assert_eq!(end.outcome, IndexOutcome::Cancelled);
}

#[test]
fn a_file_that_shrinks_during_the_pass_gives_a_typed_end_and_short_reads() {
    let directory = TempDir::new("paged-shrink");
    let text = text_of(INDEX_BATCH_PAGES * PAGE_BYTES + 2 * PAGE_BYTES);
    let path = directory.write(NAME, &text);
    let (file, _) = open(&directory);

    let mut index = PageIndex::new();
    let kept = (PAGE_BYTES + 10) as u64;
    let end = request(&file, 0).run(&CancellationToken::new(), |batch| {
        index.extend(batch.first, batch.summaries).unwrap();
        // Another program shortens the file behind the first batch.
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_len(kept))
            .unwrap();
        ControlFlow::Continue(())
    });
    assert_eq!(
        end.outcome,
        IndexOutcome::Shrunk {
            expected: text.len() as u64,
            found: (INDEX_BATCH_PAGES * PAGE_BYTES) as u64,
        }
    );

    // The pages that still exist read. A cut page and a lost page do not.
    let result = page_request(&file, &index, &[0, 1, 2]).run(&CancellationToken::new());
    assert_eq!(result.pages.len(), 1);
    assert_eq!(&result.pages[0].1[..], &text.as_bytes()[..PAGE_BYTES]);
    assert_eq!(
        result.failure,
        Some(PageReadError::ShortRead {
            page: 1,
            expected: PAGE_BYTES,
            found: 10,
        })
    );
    let pages = WorkerPages::new(Arc::clone(&file), index, None, CancellationToken::new());
    assert_eq!(pages.page(PageNumber::new(5)), Err(NotResident));
    assert_eq!(
        pages.failure(),
        Some(PageReadError::ShortRead {
            page: 5,
            expected: PAGE_BYTES,
            found: 0,
        })
    );
}

#[test]
fn a_file_that_changes_in_place_during_the_pass_fails_its_checksum() {
    let directory = TempDir::new("paged-in-place");
    let text = text_of(INDEX_BATCH_PAGES * PAGE_BYTES + PAGE_BYTES);
    let path = directory.write(NAME, &text);
    let (file, identity) = open(&directory);

    let mut index = PageIndex::new();
    let end = request(&file, 0).run(&CancellationToken::new(), |batch| {
        if batch.first.get() == 0 {
            // Another program rewrites the first bytes and keeps the size.
            let mut changed = fs::read(&path).unwrap();
            changed[..4].copy_from_slice(b"LINE");
            fs::write(&path, changed).unwrap();
            let later = identity.modified.unwrap() + Duration::from_secs(5);
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(later).unwrap();
        }
        index.extend(batch.first, batch.summaries).unwrap();
        ControlFlow::Continue(())
    });
    assert_eq!(end.outcome, IndexOutcome::Changed);

    let result = page_request(&file, &index, &[1, 0, 2]).run(&CancellationToken::new());
    assert_eq!(result.pages.len(), 1);
    assert_eq!(result.failure, Some(PageReadError::Checksum { page: 0 }));
}

#[test]
fn the_pass_ends_in_front_of_a_byte_that_is_no_text() {
    let directory = TempDir::new("paged-not-utf8");
    let text = text_of(2 * PAGE_BYTES + 100);
    let cases: [(usize, &[u8], usize); 4] = [
        // An invalid byte inside the second page.
        (PAGE_BYTES + 50, b"\xFF", PAGE_BYTES + 50),
        // The first byte of a character ends a page, and no rest follows.
        (PAGE_BYTES - 1, b"\xE2A", PAGE_BYTES - 1),
        // A character that ends a page lacks its last byte.
        (PAGE_BYTES - 2, b"\xE2\x82A", PAGE_BYTES - 2),
        // The file ends inside a character.
        (text.len() - 1, b"\xC3", text.len() - 1),
    ];
    for (at, bad, offset) in cases {
        let mut bytes = text.clone().into_bytes();
        bytes[at..at + bad.len()].copy_from_slice(bad);
        // Each case starts at a character edge, so the bytes in front are text.
        let start = (0..=at)
            .rev()
            .find(|start| text.is_char_boundary(*start))
            .unwrap();
        bytes[start..at].fill(b'-');
        fs::write(directory.join(NAME), &bytes).unwrap();
        let (file, _) = open(&directory);

        let mut index = PageIndex::new();
        let (outcome, _) = pass(&file, &mut index);
        let expected = IndexOutcome::NotUtf8 {
            offset: FileOffset::new(offset as u64),
        };
        assert_eq!(outcome, expected, "case {at}");
        assert_eq!(index.text_end().get(), offset as u64, "case {at}");
        assert!(str::from_utf8(&bytes[..offset]).is_ok());
    }
}

#[test]
fn a_pass_after_a_growth_continues_the_index_at_the_old_end() {
    let directory = TempDir::new("paged-growth");
    let text = text_of(3 * PAGE_BYTES);
    // The old end lies inside a page, and the other old end at a page edge.
    for old_len in [PAGE_BYTES + PAGE_BYTES / 2, 2 * PAGE_BYTES] {
        let old_len = (old_len..).find(|at| text.is_char_boundary(*at)).unwrap();
        let path = directory.write(NAME, &text[..old_len]);
        let (file, _) = open(&directory);
        let mut index = PageIndex::new();
        let (outcome, _) = pass(&file, &mut index);
        assert!(matches!(outcome, IndexOutcome::Complete { .. }));
        let old_last = PageWant::of(&index, PageNumber::new(index.page_count() - 1)).unwrap();

        fs::write(&path, &text).unwrap();
        // The checksum of the old last page still fits, so this is a growth.
        let checked = file.read_page(old_last.page, old_last.len, old_last.checksum);
        assert!(checked.is_ok());
        let (outcome, batches) = pass(&file, &mut index);
        assert!(matches!(outcome, IndexOutcome::Complete { .. }));
        let short = !old_len.is_multiple_of(PAGE_BYTES);
        assert_eq!(
            batches[0].first.get(),
            old_last.page.get() + u64::from(!short)
        );
        assert_eq!(index, expected_index(text.as_bytes()));
    }
}

#[test]
fn a_file_that_grows_during_the_pass_is_read_to_its_new_end() {
    let directory = TempDir::new("paged-grows");
    let text = text_of(2 * PAGE_BYTES);
    let old_len = (PAGE_BYTES / 2..)
        .find(|at| !text.is_char_boundary(*at))
        .unwrap();
    let path = directory.join(NAME);
    fs::write(&path, &text.as_bytes()[..old_len]).unwrap();
    let (file, _) = open(&directory);

    let mut index = PageIndex::new();
    let mut grown = false;
    let end = request(&file, 0).run(&CancellationToken::new(), |batch| {
        index.extend(batch.first, batch.summaries).unwrap();
        if !grown {
            // The first batch ends inside a character, and the file grows.
            grown = true;
            fs::write(&path, &text).unwrap();
        }
        ControlFlow::Continue(())
    });
    assert!(matches!(end.outcome, IndexOutcome::Complete { .. }));
    assert_eq!(index, expected_index(text.as_bytes()));
}

#[test]
fn the_page_service_checks_the_file_and_the_cancellation() {
    let directory = TempDir::new("paged-service");
    let text = text_of(3 * PAGE_BYTES);
    directory.write(NAME, &text);
    let (file, _) = open(&directory);
    let mut index = PageIndex::new();
    pass(&file, &mut index);

    // The reads are positioned, so their order moves no shared position.
    let request = page_request(&file, &index, &[2, 0]);
    let result = request.clone().run(&CancellationToken::new());
    assert_eq!(result.failure, None);
    assert_eq!(
        (result.buffer, result.revision),
        (request.buffer, request.revision)
    );
    assert_eq!(result.pages[0].0, PageNumber::new(2));
    assert_eq!(
        &result.pages[0].1[..],
        &text.as_bytes()[2 * PAGE_BYTES..3 * PAGE_BYTES]
    );
    assert_eq!(&result.pages[1].1[..], &text.as_bytes()[..PAGE_BYTES]);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let result = request.clone().run(&cancelled);
    assert_eq!(
        (result.pages.len(), result.failure),
        (0, Some(PageReadError::Cancelled))
    );

    // Another file took the path. The open file still reads the old bytes,
    // and a request for the new file does not read them.
    let replacement = directory.write("replacement", "other\n");
    fs::rename(replacement, directory.join(NAME)).unwrap();
    assert_eq!(request.clone().run(&CancellationToken::new()).failure, None);
    let (new_file, new_identity) = open(&directory);
    assert_ne!(new_identity.node, file.node());
    let mut stale = request;
    stale.node = new_file.node();
    let result = stale.run(&CancellationToken::new());
    assert_eq!(
        (result.pages.len(), result.failure),
        (0, Some(PageReadError::OtherFile))
    );
}

#[test]
fn a_pinned_page_never_leaves_the_cache_and_the_oldest_use_leaves_first() {
    let page = |fill: u8| -> Arc<[u8]> { Arc::from(vec![fill; PAGE_BYTES]) };
    let number = PageNumber::new;
    let cache = ResidentPages::new(3 * PAGE_BYTES);
    cache.pin([number(0), number(1)]);
    for at in 0..4 {
        cache.insert(number(at), page(at as u8));
    }
    // The pinned pages are outside the capacity.
    assert_eq!(cache.held_bytes(), 4 * PAGE_BYTES);

    // A read of page 2 makes page 3 the oldest use.
    assert!(cache.page(number(2)).is_ok());
    for at in 4..6 {
        cache.insert(number(at), page(at as u8));
    }
    assert_eq!(cache.held_bytes(), 5 * PAGE_BYTES);
    let held: Vec<bool> = (0..6).map(|at| cache.holds(number(at))).collect();
    assert_eq!(held, [true, true, true, false, true, true]);
    assert_eq!(cache.page(number(3)), Err(NotResident));

    // Many pages pass, and the pinned pages stay.
    for at in 6..40 {
        cache.insert(number(at), page(at as u8));
    }
    assert_eq!(cache.page(number(0)).unwrap()[0], 0);
    assert_eq!(cache.page(number(1)).unwrap()[0], 1);
    assert_eq!(cache.held_bytes(), 5 * PAGE_BYTES);

    // A page that loses its pin leaves when the capacity needs its place.
    cache.pin([number(1)]);
    assert_eq!(cache.held_bytes(), 4 * PAGE_BYTES);
    assert!(cache.holds(number(1)));
    cache.clear();
    assert_eq!(cache.held_bytes(), 0);
    assert_eq!(PAGE_CACHE_BYTES % PAGE_BYTES, 0);
}

#[test]
fn a_worker_reads_a_resident_page_without_the_file_and_stops_when_cancelled() {
    let directory = TempDir::new("paged-worker");
    let text = text_of(2 * PAGE_BYTES);
    directory.write(NAME, &text);
    let (file, _) = open(&directory);
    let mut index = PageIndex::new();
    pass(&file, &mut index);

    // The resident page holds other bytes than the file, so the read shows
    // which one answered.
    let resident = Arc::new(ResidentPages::new(PAGE_CACHE_BYTES));
    let held = vec![b'r'; PAGE_BYTES];
    resident.insert(PageNumber::new(0), Arc::from(&held[..]));
    let cancellation = CancellationToken::new();
    let pages = WorkerPages::new(
        Arc::clone(&file),
        index.clone(),
        Some(resident),
        cancellation.clone(),
    );
    assert!(pages.page(PageNumber::new(0)).as_deref() == Ok(&held[..]));
    // A resident page of another length is an older state of a last page
    // that the file grew behind, so the file answers.
    let short = Arc::new(ResidentPages::new(PAGE_CACHE_BYTES));
    short.insert(PageNumber::new(0), Arc::from(&b"resident"[..]));
    let reading = WorkerPages::new(
        Arc::clone(&file),
        index.clone(),
        Some(short),
        cancellation.clone(),
    );
    let read = reading.page(PageNumber::new(0)).unwrap();
    assert!(read[..] == text.as_bytes()[..PAGE_BYTES]);
    let from_file = pages.page(PageNumber::new(1)).unwrap();
    assert_eq!(&from_file[..], &text.as_bytes()[PAGE_BYTES..2 * PAGE_BYTES]);
    assert_eq!(pages.failure(), None);

    cancellation.cancel();
    assert_eq!(pages.page(PageNumber::new(1)), Err(NotResident));
    assert_eq!(pages.failure(), Some(PageReadError::Cancelled));

    // The same text reads through the memory pages of the core.
    let memory = MemoryPages::new(text.as_bytes());
    assert_eq!(memory.index().len_bytes(), index.len_bytes());
}
