use std::path::Path;
use std::sync::Arc;

use kvim_path::{WorktreeRelativePath, WorktreeRoot};
use kvim_runtime::{
    ProcessOutput, ProcessRequest, PublicationGate, RequestSlot, Runtime, RuntimeLimits,
};

use crate::temp::{TempDir, TempRepository, isolate_from_host};

use super::*;

/// The limit of a buffer in these tests.
const BYTES_MAX: usize = 1 << 16;

/// Runs one command through the process service of the editor.
fn run(mut command: ProcessRequest) -> ProcessOutput {
    isolate_from_host(&mut command);
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test host starts one Tokio runtime");
    tokio.block_on(async move {
        let limits = RuntimeLimits::new(1, 1).expect("every capacity is nonzero");
        let (runtime, mut events) = Runtime::<ProcessOutput>::with_limits(limits);
        let handle =
            PublicationGate::default().begin(RequestSlot::new(1), &runtime.cancellation_root());
        runtime
            .submit_process(handle, command, |output| output)
            .expect("the isolated runtime holds one free permit");
        let event = events.recv().await.expect("one result arrives");
        runtime.shutdown().await;
        event.result.expect("the development shell provides git")
    })
}

/// Returns the commit of `HEAD` in one repository.
fn head(repository: &TempRepository) -> GitHead {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repository.path())
        .output()
        .expect("the development shell provides git");
    GitHead::Commit(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Reads one path at one commit below one root.
fn read(root: &Path, head: &GitHead, path: &str) -> Result<CommittedText, GitUnavailable> {
    let root = Arc::new(WorktreeRoot::open(root).expect("the fixture root exists"));
    let path = WorktreeRelativePath::new(path).expect("the fixture path is contained");
    let request =
        CommittedTextRequest::new(root, head, path, BYTES_MAX).expect("the read can be named");
    request.publish(&run(request.command()))
}

#[test]
fn a_committed_file_reads_its_text_at_head() {
    let repository = TempRepository::new("committed-file");
    repository.file("src/one.txt", "first\n");
    repository.commit("record one file");
    repository.file("src/one.txt", "second\n");

    let text = read(repository.path(), &head(&repository), "src/one.txt");
    assert_eq!(text, Ok(CommittedText::File(b"first\n".to_vec())));
}

#[test]
fn a_root_below_the_top_level_names_its_own_paths() {
    let repository = TempRepository::new("committed-nested");
    repository.file("sub/one.txt", "nested\n");
    repository.commit("record one file");

    let text = read(&repository.join("sub"), &head(&repository), "one.txt");
    assert_eq!(text, Ok(CommittedText::File(b"nested\n".to_vec())));
}

#[test]
fn an_untracked_file_and_a_directory_hold_no_committed_text() {
    let repository = TempRepository::new("committed-absent");
    repository.file("src/one.txt", "first\n");
    repository.commit("record one file");
    repository.file("new.txt", "new\n");

    let head = head(&repository);
    assert_eq!(
        read(repository.path(), &head, "new.txt"),
        Ok(CommittedText::Absent)
    );
    assert_eq!(
        read(repository.path(), &head, "src"),
        Ok(CommittedText::NotFile)
    );
}

#[test]
fn a_directory_without_a_repository_refuses_the_read() {
    let directory = TempDir::new("committed-none");
    let head = GitHead::Commit("a".repeat(40));
    assert_eq!(
        read(&directory.path, &head, "one.txt"),
        Err(GitUnavailable::Refused)
    );
}

#[test]
fn the_read_starts_no_filter() {
    let repository = TempRepository::new("committed-filter");
    repository.file(".gitattributes", "*.txt filter=probe\n");
    repository.file("one.txt", "first\n");
    repository.commit("record one file");
    let probe = repository.join("probe-ran");
    let command = format!("touch {} && cat", probe.display());
    repository.git(&["config", "filter.probe.smudge", &command]);
    repository.git(&["config", "filter.probe.clean", &command]);

    let text = read(repository.path(), &head(&repository), "one.txt");
    assert_eq!(text, Ok(CommittedText::File(b"first\n".to_vec())));
    assert!(!probe.exists(), "the read ran the filter program");
}

#[test]
fn an_unborn_head_and_a_line_break_name_no_read() {
    let root = Arc::new(
        WorktreeRoot::open(std::env::current_dir().expect("the test holds a directory"))
            .expect("the directory is a root"),
    );
    let path = WorktreeRelativePath::new("one.txt").expect("the path is contained");
    assert!(
        CommittedTextRequest::new(Arc::clone(&root), &GitHead::Unborn, path, BYTES_MAX).is_none()
    );
    let path = WorktreeRelativePath::new("one\ntwo").expect("the path is contained");
    let head = GitHead::Commit("a".repeat(40));
    assert!(CommittedTextRequest::new(root, &head, path, BYTES_MAX).is_none());
}

#[test]
fn a_text_above_the_limit_gives_no_text() {
    let request = CommittedTextRequest {
        policy: GitExecutionPolicy::new(Arc::new(
            WorktreeRoot::open(std::env::current_dir().expect("the test holds a directory"))
                .expect("the directory is a root"),
        )),
        name: b"x".to_vec(),
        bytes_max: 2,
    };
    let output = ProcessOutput {
        status_code: Some(0),
        stdout: format!("{} blob 3\nabc\n", "a".repeat(40)).into_bytes(),
        stderr: Vec::new(),
        truncated: false,
    };
    assert_eq!(request.publish(&output), Err(GitUnavailable::OutputLimit));
}
