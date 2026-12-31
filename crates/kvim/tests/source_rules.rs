//! Source and document rules that a tool can check (D-038).
//!
//! `AGENTS.md` and `docs/architecture.md` own the rules. Each test reads the
//! repository through the manifest directory of this binary and names every
//! offender, so a failure says what to change. A check that fails on the
//! current code reports its offenders; it is never weakened to fit them.
#![cfg_attr(test, allow(clippy::absolute_paths))]

use std::collections::{BTreeMap, BTreeSet};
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

/// Returns the code lines of one source: no comment line and no doc line.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
}

/// Returns the production sources of the named crates.
fn production_sources(crates: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for name in crates {
        files(
            &root().join("crates").join(name).join("src"),
            "rs",
            0,
            &mut found,
        );
    }
    found.retain(|path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        !(name == "tests.rs" || name.ends_with("_tests.rs") || name == "test_support.rs")
    });
    assert!(
        !found.is_empty(),
        "the sweep found the sources of {crates:?}"
    );
    found
}

/// Returns every line of the sources that names one of the words.
fn lines_naming(sources: &[PathBuf], words: &[&str]) -> Vec<String> {
    let mut offenders = Vec::new();
    for path in sources {
        for (line, text) in code_lines(&read(path)) {
            if let Some(word) = words.iter().find(|word| text.contains(**word)) {
                offenders.push(format!("{}:{line}: {word}", shown(path)));
            }
        }
    }
    offenders
}

#[test]
fn the_terminal_event_loop_and_its_presentation_do_no_blocking_work() {
    // `docs/architecture.md`: the loop and the state that it owns do no
    // filesystem, process, Git, language-server, formatting, or Tree-sitter work.
    // Those jobs leave through the bounded worker service as inert requests.
    let words = [
        "std::fs",
        "tokio::fs",
        "std::process",
        "tokio::process",
        "Command::new",
        "tree_sitter",
        "kvim_syntax",
        "kvim_lsp",
        "kvim_workspace::git",
        "std::thread::sleep",
        "rustix",
    ];
    let mut sources = production_sources(&["kvim-ui", "kvim-tui"]);
    sources.push(root().join("crates/kvim/src/editor.rs"));
    assert_none(
        "the loop or the presentation names a blocking API",
        &lines_naming(&sources, &words),
    );
}

#[test]
fn the_pure_crates_read_no_clock_environment_file_or_process() {
    // `docs/architecture.md`: the core crates are deterministic. The caller
    // passes time, text, and settings in as values.
    let words = [
        "std::fs",
        "std::env",
        "std::process",
        "std::net",
        "std::thread",
        "Instant",
        "SystemTime",
        "tokio",
    ];
    let sources = production_sources(&[
        "kvim-core",
        "kvim-editor",
        "kvim-fuzzy",
        "kvim-input",
        "kvim-keymap",
        "kvim-settings",
    ]);
    assert_none(
        "a pure crate names a clock, the environment, a file, or a process",
        &lines_naming(&sources, &words),
    );
}

/// Collects the right-hand side of every named constant of the production code.
fn constant_expressions() -> BTreeMap<String, String> {
    let names: Vec<String> = crate_directories()
        .iter()
        .filter_map(|directory| directory.file_name()?.to_str().map(str::to_owned))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut found = BTreeMap::new();
    for path in production_sources(&names) {
        let text = read(&path);
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let line = line.trim_start();
            let Some(rest) = line
                .strip_prefix("pub const ")
                .or_else(|| line.strip_prefix("pub(crate) const "))
                .or_else(|| line.strip_prefix("pub(super) const "))
                .or_else(|| line.strip_prefix("const "))
            else {
                continue;
            };
            let Some((name, tail)) = rest.split_once(':') else {
                continue;
            };
            let Some((_, first)) = tail.split_once('=') else {
                continue;
            };
            let mut expression = first.trim().to_owned();
            while !expression.ends_with(';') {
                let Some(next) = lines.next() else {
                    break;
                };
                expression.push(' ');
                expression.push_str(next.trim());
            }
            found.insert(
                name.trim().to_owned(),
                expression.trim_end_matches(';').trim().to_owned(),
            );
        }
    }
    found
}

/// Evaluates the small constant expressions of the workspace.
///
/// The value of a duration is its length in milliseconds. A name, a product, a
/// sum, a difference, a power of two by shift, and a cast evaluate. Anything
/// else returns `None`, and the caller reports the constant as not checkable.
fn evaluate(expression: &str, constants: &BTreeMap<String, String>, depth: usize) -> Option<u128> {
    if depth > 8 {
        return None;
    }
    let mut text = expression.to_owned();
    for cast in [" as u64", " as usize", " as u32", " as u16", " as u8"] {
        text = text.replace(cast, "");
    }
    text = text
        .replace("Duration::from_millis(", "(")
        .replace("Duration::from_secs(", "(1000 * ");
    let tokens: Vec<String> = {
        let mut tokens = Vec::new();
        let mut current = String::new();
        for character in text.chars() {
            if character.is_alphanumeric() || character == '_' || character == ':' {
                current.push(character);
            } else {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                if !character.is_whitespace() {
                    tokens.push(character.to_string());
                }
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        tokens
    };
    let mut position = 0;
    let value = sum(&tokens, &mut position, constants, depth)?;
    (position == tokens.len()).then_some(value)
}

fn sum(
    tokens: &[String],
    position: &mut usize,
    constants: &BTreeMap<String, String>,
    depth: usize,
) -> Option<u128> {
    let mut value = product(tokens, position, constants, depth)?;
    while let Some(operator) = tokens
        .get(*position)
        .filter(|token| *token == "+" || *token == "-")
    {
        let operator = operator.clone();
        *position += 1;
        let right = product(tokens, position, constants, depth)?;
        value = if operator == "+" {
            value.checked_add(right)?
        } else {
            value.checked_sub(right)?
        };
    }
    Some(value)
}

fn product(
    tokens: &[String],
    position: &mut usize,
    constants: &BTreeMap<String, String>,
    depth: usize,
) -> Option<u128> {
    let mut value = atom(tokens, position, constants, depth)?;
    while tokens.get(*position).is_some_and(|token| token == "*") {
        *position += 1;
        value = value.checked_mul(atom(tokens, position, constants, depth)?)?;
    }
    Some(value)
}

fn atom(
    tokens: &[String],
    position: &mut usize,
    constants: &BTreeMap<String, String>,
    depth: usize,
) -> Option<u128> {
    let token = tokens.get(*position)?.clone();
    *position += 1;
    if token == "(" {
        let value = sum(tokens, position, constants, depth)?;
        if tokens.get(*position)? != ")" {
            return None;
        }
        *position += 1;
        return Some(value);
    }
    let digits: String = token
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '_')
        .collect();
    if !digits.is_empty() && token.starts_with(|c: char| c.is_ascii_digit()) {
        let suffix = &token[digits.len()..];
        if !["", "u8", "u16", "u32", "u64", "usize", "u128"].contains(&suffix) {
            return None;
        }
        return digits.replace('_', "").parse().ok();
    }
    let expression = constants.get(token.rsplit("::").next()?)?;
    evaluate(expression, constants, depth + 1)
}

/// Parses the value cell of a documentation table row.
///
/// Returns the number of bytes, or of milliseconds for a unit of time. A cell
/// with any other text names no value, and this check skips it.
fn documented_value(cell: &str) -> Option<u128> {
    let cell = cell.trim().trim_matches('`').replace(',', "");
    let mut parts = cell.split_whitespace();
    let number: u128 = parts.next()?.parse().ok()?;
    let factor = match parts.next() {
        None => 1,
        Some("KiB") => 1024,
        Some("MiB") => 1024 * 1024,
        Some("ms") => 1,
        Some("s") => 1000,
        Some(_) => return None,
    };
    parts.next().is_none().then_some(number * factor)
}

#[test]
fn a_documented_constant_value_equals_the_constant() {
    // A table row of the form `| subject | `NAME` | value | reason |` states one
    // constant. The value and the constant must agree.
    let constants = constant_expressions();
    let mut documents = Vec::new();
    files(&root().join("docs"), "md", 0, &mut documents);
    let (mut checked, mut offenders) = (0_usize, Vec::new());
    for document in documents {
        for (index, line) in read(&document).lines().enumerate() {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            if cells.len() < 5 || !cells[0].is_empty() {
                continue;
            }
            let name = cells[2].trim_matches('`');
            let Some(documented) = documented_value(cells[3]) else {
                continue;
            };
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                continue;
            }
            let place = format!("{}:{}", shown(&document), index + 1);
            let Some(expression) = constants.get(name) else {
                offenders.push(format!("{place}: {name} names no constant"));
                continue;
            };
            match evaluate(expression, &constants, 0) {
                Some(actual) if actual == documented => checked += 1,
                Some(actual) => offenders.push(format!(
                    "{place}: {name} is {actual}, the document says {documented}"
                )),
                None => offenders.push(format!(
                    "{place}: {name} = {expression} cannot be evaluated"
                )),
            }
        }
    }
    assert!(
        checked > 10,
        "the sweep checked the documented constants ({checked})"
    );
    assert_none(
        "a document states a constant value that the code does not hold",
        &offenders,
    );
}

/// Collects the Markdown documents of the repository, `AGENTS.md` aside.
fn documents() -> Vec<PathBuf> {
    let mut found = Vec::new();
    files(&root().join("docs"), "md", 0, &mut found);
    assert!(!found.is_empty(), "the sweep found the documents");
    found
}

#[test]
fn every_path_that_a_document_names_exists() {
    let mut offenders = Vec::new();
    for document in documents() {
        for (index, line) in read(&document).lines().enumerate() {
            for part in line.split('`').skip(1).step_by(2) {
                let part = part.trim_end_matches(['.', ',', ':', ';']);
                let named = part.starts_with("crates/") || part.starts_with("scripts/");
                if !named || part.contains(['*', '<', '{', ' ', '#']) || !part.contains('/') {
                    continue;
                }
                if !root().join(part).exists() {
                    offenders.push(format!("{}:{}: {part}", shown(&document), index + 1));
                }
            }
        }
    }
    assert_none("a document names a path that does not exist", &offenders);
}

#[test]
fn every_external_dependency_is_recorded_in_a_document() {
    // `docs/architecture.md`: record every new dependency in the ledger, or in
    // the more specific owning document, before the code uses it.
    let manifest = read(&root().join("Cargo.toml"));
    let text: String = documents().iter().map(|path| read(path)).collect();
    let mut inside = false;
    let mut offenders = Vec::new();
    for line in manifest.lines() {
        if line.starts_with('[') {
            inside = line.trim() == "[workspace.dependencies]";
            continue;
        }
        let Some((name, _)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if inside && !name.starts_with('#') && !name.starts_with("kvim-") {
            let recorded = text.contains(&format!("`{name}`"))
                || text.contains(&format!("`{name} "))
                // The grammar crates share one ledger entry, so one name covers them.
                || (name.starts_with("tree-sitter-") && text.contains("tree-sitter-"));
            if !recorded {
                offenders.push(name.to_owned());
            }
        }
    }
    assert_none(
        "a workspace dependency has no entry in the documents",
        &offenders,
    );
}

/// The longest descriptive sentence of a document, in words.
///
/// The global writing rule limits a descriptive sentence to 25 words.
const SENTENCE_WORDS_MAX: usize = 25;

/// The file that holds the number of long sentences of each document.
const LONG_SENTENCES_BASELINE: &str = "crates/kvim/tests/long_sentences.txt";

/// Counts the sentences of one document that exceed [`SENTENCE_WORDS_MAX`].
///
/// A code block, a table row, and a heading hold no sentence. A list marker is
/// not part of a sentence. A sentence ends at a full stop, a question mark, or
/// an exclamation mark that a space and then a capital letter or a code span follow.
fn long_sentences(text: &str) -> usize {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        let skipped = in_code || trimmed.starts_with('|') || trimmed.starts_with('#');
        if trimmed.is_empty() || skipped {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        let item = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        if trimmed.starts_with("- ") && !current.is_empty() {
            paragraphs.push(std::mem::take(&mut current));
        }
        current.push_str(item);
        current.push(' ');
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    let mut long = 0;
    for paragraph in paragraphs {
        let characters: Vec<char> = paragraph.chars().collect();
        let mut words = 0;
        let mut in_word = false;
        for (index, character) in characters.iter().enumerate() {
            if character.is_whitespace() {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
            let ends = matches!(character, '.' | '!' | '?')
                && characters
                    .get(index + 1)
                    .is_some_and(|next| next.is_whitespace())
                && characters
                    .get(index + 2)
                    .is_none_or(|next| next.is_uppercase() || *next == '`');
            if ends {
                long += usize::from(words > SENTENCE_WORDS_MAX);
                words = 0;
                in_word = false;
            }
        }
        long += usize::from(words > SENTENCE_WORDS_MAX);
    }
    long
}

#[test]
fn the_long_sentences_of_each_document_only_shrink() {
    // The rewrite of the existing long sentences is a separate pass. Until it
    // ends, no document gains a long sentence, and a document that loses one
    // lowers its number in the baseline file.
    let baseline: BTreeMap<String, usize> = read(&root().join(LONG_SENTENCES_BASELINE))
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, count) = line
                .rsplit_once(' ')
                .expect("a baseline line holds a name and a count");
            (
                name.to_owned(),
                count.parse().expect("the count is a number"),
            )
        })
        .collect();
    let mut offenders = Vec::new();
    for document in documents() {
        let name = shown(&document);
        let count = long_sentences(&read(&document));
        match baseline.get(&name) {
            Some(allowed) if count == *allowed => {}
            Some(allowed) if count < *allowed => offenders.push(format!(
                "{name}: {count} long sentences, the baseline holds {allowed}; lower the baseline"
            )),
            other => offenders.push(format!(
                "{name}: {count} sentences of more than {SENTENCE_WORDS_MAX} words, the baseline allows {}",
                other.copied().unwrap_or(0)
            )),
        }
    }
    assert_none("the long sentences of a document changed", &offenders);
}

/// The file that holds the limits that have no anchor yet.
const LIMIT_ANCHORS_BASELINE: &str = "crates/kvim/tests/limit_anchors.txt";

/// Returns the public limit constants of the workspace that name no anchor.
///
/// A limit names its anchor when its doc comment cites a decision, an anchor,
/// or a structure, or when a document names the constant in a code span.
fn unanchored_limits() -> BTreeSet<String> {
    let names: Vec<String> = crate_directories()
        .iter()
        .filter_map(|directory| directory.file_name()?.to_str().map(str::to_owned))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let documented: String = documents().iter().map(|path| read(path)).collect();
    let mut found = BTreeSet::new();
    for path in production_sources(&names) {
        let text = read(&path);
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            let line = line.trim_start();
            let Some(rest) = line
                .strip_prefix("pub const ")
                .or_else(|| line.strip_prefix("pub(crate) const "))
                .or_else(|| line.strip_prefix("pub(super) const "))
            else {
                continue;
            };
            let Some((name, kind)) = rest.split_once(':') else {
                continue;
            };
            let kind = kind.trim_start();
            let integer = kind.starts_with('u') || kind.starts_with("NonZero");
            let limit = ["_MAX", "_LIMIT", "_CAP", "_CAPACITY"]
                .iter()
                .any(|suffix| name.contains(suffix));
            if !integer || !limit {
                continue;
            }
            let doc: String = lines[..index]
                .iter()
                .rev()
                .take_while(|above| {
                    above.trim_start().starts_with("///") || above.trim_start().starts_with("#[")
                })
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            let anchored = ["D-0", "nchor", "tructure"]
                .iter()
                .any(|word| doc.contains(word))
                || documented.contains(&format!("`{name}`"));
            if !anchored {
                found.insert(name.to_owned());
            }
        }
    }
    assert!(
        !found.is_empty() || documented.len() > 1000,
        "the sweep read the limits"
    );
    found
}

#[test]
fn the_limits_without_an_anchor_only_shrink() {
    // D-022: every limit names its anchor. Until the limits plan ends, the
    // baseline holds the limits that do not. A new limit needs its anchor, and a
    // limit that gains one leaves the baseline.
    let baseline: BTreeSet<String> = read(&root().join(LIMIT_ANCHORS_BASELINE))
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let current = unanchored_limits();
    let mut offenders: Vec<String> = current
        .difference(&baseline)
        .map(|name| format!("{name} names no anchor: cite a decision, an anchor, or a structure in its doc comment"))
        .collect();
    offenders.extend(baseline.difference(&current).map(|name| {
        format!("{name} has an anchor or no longer exists: remove it from the baseline")
    }));
    assert_none("the limits without an anchor changed", &offenders);
}

/// The largest production source file, in lines (D-044).
///
/// The guideline is about 1,000 lines. A cohesive file may pass it slightly.
const FILE_LINES_MAX: usize = 1_200;

/// The file that holds the line count of each file above [`FILE_LINES_MAX`].
const FILE_SIZES_BASELINE: &str = "crates/kvim/tests/file_sizes.txt";

#[test]
fn production_files_stay_near_one_thousand_lines() {
    // A file above the maximum sits in the baseline, and its count only falls. A
    // file that falls to the maximum or below leaves the baseline.
    let baseline: BTreeMap<String, usize> = read(&root().join(FILE_SIZES_BASELINE))
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, count) = line
                .rsplit_once(' ')
                .expect("a baseline line holds a name and a count");
            (
                name.to_owned(),
                count.parse().expect("the count is a number"),
            )
        })
        .collect();
    let mut current = BTreeMap::new();
    for directory in crate_directories() {
        let mut sources = Vec::new();
        files(&directory.join("src"), "rs", 0, &mut sources);
        for path in sources {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name == "tests.rs" || name == "test_support.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let lines = read(&path).lines().count();
            if lines > FILE_LINES_MAX {
                current.insert(shown(&path), lines);
            }
        }
    }
    let mut offenders = Vec::new();
    for (name, lines) in &current {
        match baseline.get(name) {
            Some(allowed) if lines == allowed => {}
            Some(allowed) if lines < allowed => {
                offenders.push(format!(
                    "{name}: {lines} lines, the baseline holds {allowed}; lower the baseline"
                ));
            }
            Some(allowed) => offenders.push(format!(
                "{name}: {lines} lines, the baseline allows {allowed}"
            )),
            None => offenders.push(format!(
                "{name}: {lines} lines, above {FILE_LINES_MAX}; split the file along its units"
            )),
        }
    }
    for name in baseline.keys().filter(|name| !current.contains_key(*name)) {
        offenders.push(format!(
            "{name} is at or below {FILE_LINES_MAX} lines or gone; remove it from the baseline"
        ));
    }
    assert_none(
        "the production files above the size guideline changed",
        &offenders,
    );
}
