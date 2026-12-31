use kvim_path::{WorktreeRelativePath, WorktreeRoot};

use super::{
    Acceptance, BufferId, Candidate, CandidateCoverage, GitStatus, Picker, PickerKind,
    PreviewTarget,
};
use crate::temp::TempDir;

fn root(label: &str) -> (TempDir, WorktreeRoot) {
    let directory = TempDir::new(label);
    let root = WorktreeRoot::open(&directory.path).expect("the fixture root exists");
    (directory, root)
}

fn file(root: &WorktreeRoot, path: &str) -> Candidate {
    Candidate::file(
        root,
        WorktreeRelativePath::new(path).expect("the fixture path is valid"),
    )
}

fn picker(names: &[&str]) -> Picker {
    let (_directory, root) = root("picker");
    let mut picker = Picker::new(PickerKind::Files, root.as_path().to_path_buf());
    let candidates = names.iter().map(|name| file(&root, name)).collect();
    picker.set_candidates(candidates, CandidateCoverage::Complete);
    picker
}

fn rows(picker: &Picker) -> Vec<String> {
    picker
        .matches()
        .iter()
        .filter_map(|index| picker.candidate(*index))
        .map(Candidate::row)
        .collect()
}

#[test]
fn the_row_shows_the_filename_before_its_directory() {
    let (_directory, root) = root("picker-row");
    let candidate = file(&root, "src/tui/picker.rs");
    assert_eq!(candidate.row(), "picker.rs  src/tui");
    assert_eq!(candidate.name(), "picker.rs");
    assert_eq!(candidate.directory(), "src/tui");
}

#[test]
fn a_matched_row_shows_the_line_and_its_text() {
    let (_directory, root) = root("picker-match");
    let candidate = Candidate::matched(
        &root,
        WorktreeRelativePath::new("src/main.rs").expect("the fixture path is valid"),
        41,
        4,
        "  fn main()",
    );
    assert_eq!(candidate.row(), "main.rs:42  src  fn main()");
    assert_eq!(
        candidate.acceptance(),
        Acceptance::OpenFile {
            path: root.as_path().join("src/main.rs"),
            line: 41,
            byte_column: 4,
        }
    );
}

#[test]
fn the_best_match_sits_at_the_top_of_the_list() {
    let mut picker = picker(&["src/domain.rs", "src/main.rs", "docs/manual.md"]);
    picker.set_query("main");
    assert_eq!(
        rows(&picker).first().map(String::as_str),
        Some("main.rs  src")
    );
}

#[test]
fn the_selection_follows_its_candidate_into_a_replaced_list() {
    let (_directory, root) = root("picker-follow");
    let mut picker = Picker::new(PickerKind::Files, root.as_path().to_path_buf());
    let files = |names: &[&str]| names.iter().map(|name| file(&root, name)).collect();
    picker.set_candidates(
        files(&["a.rs", "b.rs", "c.rs"]),
        CandidateCoverage::Complete,
    );
    picker.select_next();
    picker.select_next();
    assert_eq!(picker.selected().map(Candidate::name), Some("c.rs"));

    picker.set_candidates(
        files(&["new.rs", "c.rs", "a.rs", "b.rs"]),
        CandidateCoverage::Complete,
    );
    assert_eq!(picker.selected().map(Candidate::name), Some("c.rs"));
    assert_eq!(picker.selected_row(), Some(1));

    // Position 1 of the new list holds another file, so the best row wins.
    picker.set_candidates(
        files(&["x.rs", "y.rs", "z.rs"]),
        CandidateCoverage::Complete,
    );
    assert_eq!(picker.selected().map(Candidate::name), Some("x.rs"));
}

#[test]
fn a_candidate_list_above_the_bound_reports_the_truncation() {
    let (_directory, root) = root("picker-bound");
    let mut picker = Picker::new(PickerKind::Files, root.as_path().to_path_buf());
    let candidates = (0..super::PICKER_CANDIDATES_MAX + 8)
        .map(|index| file(&root, &format!("file{index}.rs")))
        .collect();
    picker.set_candidates(candidates, CandidateCoverage::Complete);
    assert!(picker.is_truncated());
    assert_eq!(picker.matches().len(), super::PICKER_CANDIDATES_MAX);
}

#[test]
fn a_file_candidate_previews_the_start_and_marks_no_line() {
    let (_directory, root) = root("picker-preview");
    let candidate = file(&root, "a.rs");
    let (_, path, target) = candidate.preview().expect("a file row shows a preview");
    assert_eq!(path, root.as_path().join("a.rs"));
    assert_eq!(target, PreviewTarget::Start);
    assert!(!target.marks(0), "a file row marks no line");

    let matched = Candidate::matched(
        &root,
        WorktreeRelativePath::new("a.rs").expect("the fixture path is valid"),
        4,
        0,
        "text",
    );
    let (_, _, target) = matched.preview().expect("a match row shows a preview");
    assert!(target.marks(4), "a match row marks its own line");
}

#[test]
fn a_buffer_candidate_needs_no_file_read() {
    let (_directory, root) = root("picker-buffer");
    let candidate = Candidate::buffer(
        root.as_path(),
        BufferId::new(3),
        Some(&root.as_path().join("src/main.rs")),
        "main.rs",
    );
    assert_eq!(candidate.preview(), None);
    assert_eq!(candidate.row(), "main.rs  src");
}

#[test]
fn a_change_row_shows_the_git_mark_and_the_source_and_opens_the_first_change() {
    let (_directory, root) = root("picker-change");
    let relative = WorktreeRelativePath::new("src/lib.rs").expect("the fixture path is valid");
    let path = root.as_path().join(relative.as_path());
    let marked = Candidate::change(
        root.as_path(),
        path.clone(),
        Some(relative),
        7,
        Some(GitStatus::Untracked),
        "agent",
    );
    assert_eq!(marked.row(), "□ lib.rs  src  agent");
    assert_eq!(
        marked.acceptance(),
        Acceptance::OpenFile {
            path: path.clone(),
            line: 7,
            byte_column: 0,
        }
    );
    let (_, previewed, target) = marked.preview().expect("a contained file has a preview");
    assert_eq!(previewed, path.as_path());
    assert_eq!(target, PreviewTarget::Match { line: 7 });

    let bare = Candidate::change(root.as_path(), path, None, 0, None, "");
    assert_eq!(bare.row(), "  lib.rs  src");
    assert_eq!(bare.preview(), None);
}

#[test]
fn the_change_picker_keeps_the_given_order_for_an_empty_query() {
    let (_directory, root) = root("picker-change-order");
    let mut picker = Picker::new(PickerKind::Changes, root.as_path().to_path_buf());
    let candidates = ["z.rs", "a.rs", "m.rs"]
        .iter()
        .map(|name| Candidate::change(root.as_path(), root.as_path().join(name), None, 0, None, ""))
        .collect();
    picker.set_candidates(candidates, CandidateCoverage::Complete);
    let names: Vec<&str> = picker
        .matches()
        .iter()
        .filter_map(|index| picker.candidate(*index))
        .map(Candidate::name)
        .collect();
    assert_eq!(names, ["z.rs", "a.rs", "m.rs"]);
    assert_eq!(PickerKind::Changes.title(), "Changes");
}
