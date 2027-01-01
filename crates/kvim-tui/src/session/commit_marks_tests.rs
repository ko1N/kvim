//! Tests of the commit marks unit with a real repository. They build no session.

use std::io::Write as _;
use std::process::{Command, Stdio};

use kvim_core::{CharRange, EditTransaction, HunkKind, TextChange};
use kvim_path::WorktreeRelativePath;
use kvim_runtime::ProcessOutput;
use kvim_workspace::temp::TempRepository;
use kvim_workspace::{FileBuffer, load};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::session::env::Env;
use crate::session::test_unit::env;

/// Runs one process request to its end on this thread.
fn run(request: &ProcessRequest) -> ProcessOutput {
    let mut command = Command::new(&request.program);
    command
        .args(&request.args)
        .current_dir(request.current_dir.as_ref().expect("git runs in the root"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &request.dropped_variables {
        command.env_remove(name);
    }
    command.envs(
        request
            .child_variables
            .iter()
            .map(|(name, value)| (name, value)),
    );
    let mut child = command.spawn().expect("the development shell provides git");
    child
        .stdin
        .take()
        .expect("the input is piped")
        .write_all(&request.stdin)
        .expect("git reads its input");
    let output = child.wait_with_output().expect("git ends");
    ProcessOutput {
        status_code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
        truncated: false,
    }
}

/// Returns the commit of `HEAD` of one repository.
fn head(repository: &TempRepository) -> GitHead {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repository.path())
        .output()
        .expect("the development shell provides git");
    GitHead::Commit(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Loads one file of the repository as a buffer.
fn file(env: &Env, name: &str) -> FileBuffer {
    let path = WorktreeRelativePath::new(name).expect("the name is relative");
    let loaded = load(&env.root, &path, &env.settings.files).expect("the file loads");
    let text = TextBuffer::from_text(&loaded.text);
    FileBuffer::loaded(text, loaded.target, loaded.identity)
}

fn text_bytes_max(env: &Env) -> usize {
    usize::try_from(env.settings.files.large_file_bytes).expect("the threshold fits")
}

/// Takes the next read with no Git state of any path.
fn text_job(marks: &mut CommitMarks, env: &Env, buffers: &Buffers) -> Option<CommitTextJob> {
    marks.take_text_job(&ScanContext {
        buffers,
        root: &env.root,
        status: &|_| None,
        text_bytes_max: text_bytes_max(env),
    })
}

/// Inserts one line at the start of one buffer.
fn edit(buffers: &mut Buffers, buffer: BufferId) {
    let text = buffers
        .get_mut(buffer)
        .expect("the buffer is loaded")
        .text_mut();
    let start = text.char_position(0).expect("zero is a position");
    let range = CharRange::new(start, start).expect("the range is empty");
    text.apply(EditTransaction::single(
        start,
        TextChange::replace(range, "top\n".to_owned()),
    ))
    .expect("the change fits");
}

/// Returns the kind of each line of one buffer.
fn kinds(marks: &CommitMarks, buffers: &Buffers, buffer: BufferId) -> Vec<Option<HunkKind>> {
    let lines = buffers.get(buffer).expect("loaded").text().line_count();
    let shown = marks.marks(buffer).expect("the buffer has marks");
    (0..lines).map(|line| shown.kind(line)).collect()
}

/// A repository with one committed file that the worktree changed.
fn changed_repository(label: &str) -> TempRepository {
    let repository = TempRepository::new(label);
    repository.file("one.txt", "a\nb\n");
    repository.commit("record one file");
    repository.file("one.txt", "a\nB\nnew\n");
    repository
}

#[test]
fn a_read_and_a_difference_mark_each_changed_line() {
    let repository = changed_repository("marks-kinds");
    let env = env(repository.path());
    let (buffers, buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));

    let job = text_job(&mut marks, &env, &buffers).expect("the buffer needs its text");
    let output = run(&job.command());
    assert!(!marks.apply_text(job.publish(&output), &buffers));
    assert!(
        text_job(&mut marks, &env, &buffers).is_none(),
        "one read for each HEAD"
    );

    let job = marks
        .take_difference_job(&buffers)
        .expect("the revision needs marks");
    assert!(marks.apply_difference(job.run(&CancellationToken::new()), &buffers));
    assert_eq!(
        kinds(&marks, &buffers, buffer),
        vec![None, Some(HunkKind::Changed), Some(HunkKind::Added)]
    );
    assert!(marks.take_difference_job(&buffers).is_none());
}

#[test]
fn an_obsolete_difference_shows_nothing_and_the_new_revision_follows() {
    let repository = changed_repository("marks-obsolete");
    let env = env(repository.path());
    let (mut buffers, buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));
    let job = text_job(&mut marks, &env, &buffers).expect("the buffer needs its text");
    let output = run(&job.command());
    marks.apply_text(job.publish(&output), &buffers);

    let job = marks
        .take_difference_job(&buffers)
        .expect("the revision needs marks");
    edit(&mut buffers, buffer);
    assert!(
        marks.take_difference_job(&buffers).is_none(),
        "one difference runs at a time"
    );
    assert!(
        !marks.apply_difference(job.run(&CancellationToken::new()), &buffers),
        "the result is obsolete"
    );
    assert!(marks.marks(buffer).is_none());

    let job = marks
        .take_difference_job(&buffers)
        .expect("the new revision waits");
    assert!(marks.apply_difference(job.run(&CancellationToken::new()), &buffers));
    assert_eq!(
        kinds(&marks, &buffers, buffer),
        vec![
            Some(HunkKind::Added),
            None,
            Some(HunkKind::Changed),
            Some(HunkKind::Added)
        ]
    );
}

#[test]
fn a_new_head_reads_the_text_again_and_drops_an_older_read() {
    let repository = changed_repository("marks-head");
    let env = env(repository.path());
    let (buffers, _) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    let first = head(&repository);
    marks.set_head(Some(&first));
    let job = text_job(&mut marks, &env, &buffers).expect("the buffer needs its text");
    let output = run(&job.command());

    repository.commit("record the change");
    let second = head(&repository);
    marks.set_head(Some(&second));
    assert!(!marks.apply_text(job.publish(&output), &buffers));
    let job = text_job(&mut marks, &env, &buffers).expect("the new HEAD needs a read");
    assert_eq!(job.key.head, second);
}

#[test]
fn a_new_file_is_added_as_a_whole_without_a_read() {
    let repository = changed_repository("marks-untracked");
    repository.file("new.txt", "x\ny\n");
    let env = env(repository.path());
    let (buffers, buffer) = Buffers::new(file(&env, "new.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));
    let job = marks.take_text_job(&ScanContext {
        buffers: &buffers,
        root: &env.root,
        status: &|_| Some(GitStatus::Untracked),
        text_bytes_max: text_bytes_max(&env),
    });
    assert!(job.is_none());
    assert_eq!(marks.marks(buffer), Some(&LineMarks::AllAdded));

    // A commit that does not hold the path reads as a new file too.
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));
    let job = text_job(&mut marks, &env, &buffers).expect("the state is unknown");
    let output = run(&job.command());
    assert!(marks.apply_text(job.publish(&output), &buffers));
    assert_eq!(marks.marks(buffer), Some(&LineMarks::AllAdded));
}

#[test]
fn a_workspace_without_a_repository_has_no_marks_and_no_job() {
    let repository = changed_repository("marks-none");
    let env = env(repository.path());
    let (buffers, buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    assert!(text_job(&mut marks, &env, &buffers).is_none());
    assert!(marks.take_difference_job(&buffers).is_none());
    assert!(marks.marks(buffer).is_none());
}

#[test]
fn a_failed_read_is_not_asked_again_for_the_same_head() {
    let repository = changed_repository("marks-failed");
    let env = env(repository.path());
    let (buffers, buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));
    let _job = text_job(&mut marks, &env, &buffers).expect("the buffer needs its text");
    marks.abandon_text();
    assert!(text_job(&mut marks, &env, &buffers).is_none());
    assert!(marks.marks(buffer).is_none());
}

#[test]
fn a_replaced_job_is_named_for_its_cancellation() {
    let repository = changed_repository("marks-replaced");
    let env = env(repository.path());
    let (mut buffers, buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));

    let _old = text_job(&mut marks, &env, &buffers).expect("the buffer needs its text");
    assert_eq!(marks.take_replaced(&buffers), ReplacedJobs::default());
    repository.commit("record the change");
    marks.set_head(Some(&head(&repository)));
    let replaced = marks.take_replaced(&buffers);
    assert!(
        replaced.text && !replaced.difference,
        "a new HEAD replaces the read"
    );
    let read = text_job(&mut marks, &env, &buffers).expect("the newer read starts at once");
    let output = run(&read.command());
    marks.apply_text(read.publish(&output), &buffers);

    let _old = marks
        .take_difference_job(&buffers)
        .expect("the revision needs marks");
    assert_eq!(marks.take_replaced(&buffers), ReplacedJobs::default());
    edit(&mut buffers, buffer);
    let replaced = marks.take_replaced(&buffers);
    assert!(
        replaced.difference && !replaced.text,
        "an edit replaces the difference"
    );
    assert!(
        marks.take_difference_job(&buffers).is_some(),
        "the newer difference starts at once"
    );
}

#[test]
fn the_commit_marks_follow_the_present_size_of_the_buffer() {
    let repository = changed_repository("marks-threshold");
    let env = env(repository.path());
    // The worktree file holds 8 bytes.
    let (buffers, _buffer) = Buffers::new(file(&env, "one.txt"));
    let mut marks = CommitMarks::default();
    marks.set_head(Some(&head(&repository)));
    let mut scan = |text_bytes_max| {
        marks.take_text_job(&ScanContext {
            buffers: &buffers,
            root: &env.root,
            status: &|_| None,
            text_bytes_max,
        })
    };

    assert!(scan(7).is_none(), "8 bytes are above the threshold of 7");
    assert!(
        scan(8).is_some(),
        "a buffer at the threshold reads its text"
    );
}

#[test]
fn a_large_buffer_within_the_threshold_gets_the_marks_of_its_rope() {
    let base = Arc::new(TextBuffer::from_text("a\nb\n"));
    let pages = kvim_core::MemoryPages::new(b"a\nB\nnew\n");
    let mut paged =
        kvim_core::PagedText::new(pages.index(), Arc::new(pages), kvim_core::LineEnding::Lf);
    paged.finish_load();
    let job = |text: TextBuffer| CommitDifferenceJob {
        buffer: BufferId::new(1),
        key: ReadKey {
            path: WorktreeRelativePath::new("one.txt").expect("the name is relative"),
            head: GitHead::Commit("0".repeat(40)),
        },
        revision: text.revision(),
        base: Arc::clone(&base),
        text,
    };
    let cancellation = CancellationToken::new();

    let large = job(TextBuffer::paged(paged)).run(&cancellation);
    let whole = job(TextBuffer::from_text("a\nB\nnew\n")).run(&cancellation);

    assert!(matches!(&large.marks, LineMarks::Runs(runs) if !runs.is_empty()));
    assert_eq!(large.marks, whole.marks);
}
