//! Source and document rules that a tool can check (D-038).
//!
//! `AGENTS.md` and `docs/architecture.md` own the rules. Each test reads the
//! repository through the manifest directory of this binary and names every
//! offender, so a failure says what to change. A check that fails on the
//! current code reports its offenders; it is never weakened to fit them.
#![cfg_attr(test, allow(clippy::absolute_paths))]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The largest directory depth that a sweep walks.
const DEPTH_MAX: usize = 8;

/// The largest inline test module that `AGENTS.md` accepts, in lines.
///
/// `AGENTS.md` writes "roughly 30 lines or fewer".
const INLINE_TESTS_LINES_MAX: usize = 30;

/// The document that holds the migration notes, as the heading names it.
const MIGRATION_HEADING: &str = "### Migration Notes";

/// The packages that `AGENTS.md` lists as supported external packages.
const SUPPORTED_PACKAGES: [&str; 12] = [
    "kvim-path",
    "kvim-fuzzy",
    "kvim-core",
    "kvim-settings",
    "kvim-keymap",
    "kvim-input",
    "kvim-editor",
    "kvim-syntax",
    "kvim-lsp",
    "kvim-language",
    "kvim-ui",
    "kvim-embed",
];

/// Returns the root directory of this repository.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Reads one text file of the repository.
fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()))
}

/// Collects every file with one extension below one directory.
fn files(directory: &Path, extension: &str, depth: usize, found: &mut Vec<PathBuf>) {
    assert!(
        depth < DEPTH_MAX,
        "the sweep stays below {DEPTH_MAX} directories"
    );
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("the directory lists its entries").path();
        if path.is_dir() {
            files(&path, extension, depth + 1, found);
        } else if path.extension().is_some_and(|found| found == extension) {
            found.push(path);
        }
    }
    found.sort();
}

/// Returns the directory of every crate.
fn crate_directories() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(root().join("crates"))
        .expect("the workspace holds its crates")
        .map(|entry| {
            entry
                .expect("the crates directory lists its entries")
                .path()
        })
        .filter(|path| path.join("Cargo.toml").is_file())
        .collect();
    found.sort();
    assert!(
        found.len() > 1,
        "the sweep found the crates of this workspace"
    );
    found
}

/// Returns the Rust sources below the `src` directory of every crate.
fn crate_sources() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for directory in crate_directories() {
        files(&directory.join("src"), "rs", 0, &mut found);
    }
    found
}

/// Returns the path of one file relative to the repository root.
fn shown(path: &Path) -> String {
    path.strip_prefix(root())
        .unwrap_or(path)
        .components()
        .filter(|part| part.as_os_str() != "..")
        .collect::<PathBuf>()
        .display()
        .to_string()
}

/// Fails with every offender of one rule.
fn assert_none(rule: &str, offenders: &[String]) {
    assert!(
        offenders.is_empty(),
        "{rule}:\n  {}",
        offenders.join("\n  ")
    );
}

#[test]
fn documents_hold_no_history_of_the_project() {
    // A plan or a slice names how the work was done, not what the code does.
    // The ledger and the migration notes may name the change that they record.
    let mut offenders = Vec::new();
    let mut documents = Vec::new();
    files(&root().join("docs"), "md", 0, &mut documents);
    for document in documents {
        if document
            .file_name()
            .is_some_and(|name| name == "decisions.md")
        {
            continue;
        }
        let mut in_migration_notes = false;
        for (index, line) in read(&document).lines().enumerate() {
            if line.starts_with('#') {
                in_migration_notes = line.trim_end() == MIGRATION_HEADING;
            }
            if in_migration_notes {
                continue;
            }
            let lowered = line.to_lowercase();
            let history = [
                "plan 0", "slice 0", "slice 1", "slice 2", "slice 3", "slice 4",
            ]
            .iter()
            .any(|word| lowered.contains(word))
                || lowered.contains("implementation slice");
            if history {
                offenders.push(format!(
                    "{}:{}: {}",
                    shown(&document),
                    index + 1,
                    line.trim()
                ));
            }
        }
    }
    assert_none(
        "a document names a plan or a slice outside the migration notes",
        &offenders,
    );
}

/// Returns the identifiers that the ledger defines.
fn ledger_ids() -> BTreeSet<String> {
    read(&root().join("docs/decisions.md"))
        .lines()
        .filter_map(|line| line.strip_prefix("**D-"))
        .map(|rest| format!("D-{}", rest.chars().take(3).collect::<String>()))
        .collect()
}

/// Returns the identifiers `D-nnn` that one text cites.
fn cited_ids(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let bytes = line.as_bytes();
        for start in 0..bytes.len().saturating_sub(4) {
            let boundary = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if boundary
                && bytes[start] == b'D'
                && bytes[start + 1] == b'-'
                && bytes[start + 2..start + 5].iter().all(u8::is_ascii_digit)
                && bytes
                    .get(start + 5)
                    .is_none_or(|next| !next.is_ascii_digit())
            {
                found.push((index + 1, line[start..start + 5].to_owned()));
            }
        }
    }
    found
}

#[test]
fn every_cited_decision_exists_in_the_ledger() {
    let ledger = ledger_ids();
    assert!(ledger.len() > 2, "the ledger holds its decisions");
    let mut texts = vec![root().join("AGENTS.md")];
    files(&root().join("docs"), "md", 0, &mut texts);
    files(&root().join("crates"), "rs", 0, &mut texts);
    files(&root().join("scripts"), "sh", 0, &mut texts);
    let mut offenders = Vec::new();
    for path in texts {
        for (line, id) in cited_ids(&read(&path)) {
            if !ledger.contains(&id) {
                offenders.push(format!("{}:{line}: {id}", shown(&path)));
            }
        }
    }
    assert_none(
        "a text cites a decision that the ledger does not hold",
        &offenders,
    );
}

#[test]
fn every_owning_section_of_the_ledger_exists() {
    // `Owning architecture section: [Name](file.md#anchor)` or
    // `[Name](file.md), Heading`: the file exists, and a named heading exists.
    let docs = root().join("docs");
    let mut offenders = Vec::new();
    for (index, line) in read(&docs.join("decisions.md")).lines().enumerate() {
        let Some(rest) = line
            .trim_start_matches("- ")
            .strip_prefix("Owning architecture section:")
        else {
            continue;
        };
        let mut remaining = rest;
        while let Some(open) = remaining.find("](") {
            let after = &remaining[open + 2..];
            let Some(close) = after.find(')') else {
                break;
            };
            let target = &after[..close];
            let file = target.split('#').next().unwrap_or_default();
            let name = remaining[..open]
                .rsplit('[')
                .next()
                .unwrap_or_default()
                .trim();
            if !file.is_empty() && !docs.join(file).is_file() {
                offenders.push(format!("decisions.md:{}: {file} does not exist", index + 1));
            } else if !file.is_empty() && !name.is_empty() {
                let headings: Vec<String> = read(&docs.join(file))
                    .lines()
                    .filter(|candidate| candidate.starts_with('#'))
                    .map(|candidate| candidate.trim_start_matches('#').trim().to_lowercase())
                    .collect();
                if !headings
                    .iter()
                    .any(|heading| *heading == name.to_lowercase())
                {
                    offenders.push(format!(
                        "decisions.md:{}: {file} has no heading \"{name}\"",
                        index + 1
                    ));
                }
            }
            remaining = &after[close..];
        }
    }
    assert_none("a decision names a section that does not exist", &offenders);
}

#[test]
fn unit_tests_follow_the_placement_rule() {
    let mut offenders = Vec::new();
    for path in crate_sources() {
        let text = read(&path);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let root_file = name == "lib.rs" || name == "main.rs";
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if line.trim() == "#[cfg(test)]"
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with("#[path"))
            {
                // A declared test file belongs to the module of the same stem.
                let declared = lines[index + 1]
                    .split('"')
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let stem = name.trim_end_matches(".rs");
                let expected = format!("{stem}_tests.rs");
                if root_file {
                    offenders.push(format!(
                        "{}:{}: a crate root declares `mod tests;` without a path",
                        shown(&path),
                        index + 2
                    ));
                } else if declared != expected && stem != "mod" {
                    offenders.push(format!(
                        "{}:{}: the tests of {name} live in {expected}, not {declared}",
                        shown(&path),
                        index + 2
                    ));
                }
            }
            if line.trim() == "#[cfg(test)]"
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with("mod tests {"))
            {
                let length = lines[index + 1..]
                    .iter()
                    .position(|next| *next == "}")
                    .map_or(0, |end| end + 1);
                if length > INLINE_TESTS_LINES_MAX {
                    offenders.push(format!(
                        "{}:{}: an inline test module of {length} lines",
                        shown(&path),
                        index + 2
                    ));
                }
            }
        }
        if root_file && text.contains("_tests.rs\"") {
            offenders.push(format!(
                "{}: a crate root keeps its tests in src/tests.rs",
                shown(&path)
            ));
        }
    }
    assert_none(
        "a test file or a test module breaks the placement rule of AGENTS.md",
        &offenders,
    );
}

#[test]
fn members_declare_dependencies_only_through_the_workspace_table() {
    let mut offenders = Vec::new();
    for directory in crate_directories() {
        let path = directory.join("Cargo.toml");
        let mut dependency_section = false;
        for (index, line) in read(&path).lines().enumerate() {
            if line.starts_with('[') {
                dependency_section = line.contains("dependencies");
                continue;
            }
            if !dependency_section || line.trim().is_empty() {
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let name = name.trim().trim_end_matches(".workspace");
            let place = format!("{}:{}", shown(&path), index + 1);
            if !(line.contains(".workspace = true") || value.contains("workspace = true")) {
                offenders.push(format!("{place}: {name} declares its own version or path"));
            }
        }
    }
    assert_none(
        "a member breaks the dependency rule of AGENTS.md",
        &offenders,
    );
}

#[test]
fn every_crate_inherits_the_workspace_lints() {
    let mut offenders = Vec::new();
    for directory in crate_directories() {
        let path = directory.join("Cargo.toml");
        let text = read(&path);
        let table = text.find("[lints]").map(|start| &text[start..]);
        if !table.is_some_and(|table| {
            table
                .lines()
                .take(2)
                .any(|line| line.trim() == "workspace = true")
        }) {
            offenders.push(shown(&path));
        }
        for source in ["src/lib.rs", "src/main.rs"] {
            let source = directory.join(source);
            if source.is_file() && read(&source).contains("allow(missing_docs)") {
                offenders.push(format!("{}: allows missing_docs", shown(&source)));
            }
        }
    }
    assert_none("a crate drops the workspace lints", &offenders);
}

#[test]
fn every_supported_package_ships_a_runnable_example() {
    let mut offenders = Vec::new();
    for package in SUPPORTED_PACKAGES {
        let mut examples = Vec::new();
        files(
            &root().join("crates").join(package).join("examples"),
            "rs",
            0,
            &mut examples,
        );
        if examples.is_empty() {
            offenders.push(format!("crates/{package} has no example under examples/"));
        }
    }
    assert_none(
        "a supported package lacks the example that AGENTS.md requires",
        &offenders,
    );
}
