//! One structural check: only `kvim-keymap` matches keys against a table.
//!
//! `docs/input-actions.md` states that the shared registry is the only source
//! of dispatch, conflicts, help, and which-key. A second table would compile
//! and pass every behaviour test, so this check reads the sources of
//! `kvim-input`, `kvim-tui`, and the embedded editor instead.
//!
//! The check scans production code only. It permits the generic shared
//! resolver and the dialog key adapter. The dialog consumes direct choices and
//! navigation before the mapping registry. The check drops every `*_tests.rs`
//! file, every item below a `#[cfg(test)]` attribute, every comment, and the
//! content of every string and character literal.
#![cfg_attr(test, allow(clippy::absolute_paths))]

use std::fs;
use std::path::{Path, PathBuf};

/// The crates that must hold no key table of their own.
///
/// `kvim-editor` is the embedded editor state. `kvim-tui` owns the standalone
/// session and the embedded presentation. `kvim-input` owns the kvim preset
/// over the shared registry.
const SCANNED_CRATES: &[&str] = &["kvim-input", "kvim-tui", "kvim-editor"];

/// The one file that builds the kvim binding table.
///
/// It names every key of the preset, so it is the only production file that may
/// mention a key code.
const BINDING_TABLE: &str = "kvim-input/src/registry.rs";

/// The one file that adapts the shared resolver to the standalone editor.
///
/// It reads the chord and the code of one key to recognize the two cancel keys.
/// That predicate maps no key to a command, so it is no second table.
const SHARED_ADAPTER: &str = "kvim-input/src/resolver.rs";

/// The standalone dialog adapter.
///
/// It converts terminal-neutral keys to the generic dialog vocabulary. It owns
/// no pending sequence and maps no key to an editor command.
const DIALOG_ADAPTER: &str = "kvim-tui/src/session/confirm.rs";

/// The owner of the session, which held the dialog adapter before the split
/// into files. It compares a key with the stop key and with the step back of
/// the which-key overlay, and it maps no key to an editor command.
/// The session root, its event loop, and its key handling form the session owner. The event loop
/// owns the Ctrl-C key of the host, and the key handling steps a which-key sequence back with Backspace.
const SESSION_OWNERS: [&str; 3] = [
    "kvim-tui/src/session.rs",
    "kvim-tui/src/session/event_loop.rs",
    "kvim-tui/src/session/keys.rs",
];

/// One production source file with its workspace-relative name.
struct Source {
    name: String,
    code: String,
}

/// Returns the workspace root of this repository.
fn workspace_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("the crate lives two directories below the workspace root")
        .to_path_buf()
}

/// Collects every production source file of the scanned crates.
fn production_sources() -> Vec<Source> {
    let root = workspace_root();
    let mut sources = Vec::new();
    for crate_name in SCANNED_CRATES {
        let directory = root.join("crates").join(crate_name).join("src");
        assert!(
            directory.is_dir(),
            "{} must hold the sources that this check reads",
            directory.display()
        );
        collect(&directory, &format!("{crate_name}/src"), &mut sources);
    }
    assert!(
        sources.len() > 10,
        "the check read {} files, so it found no sources to scan",
        sources.len()
    );
    sources
}

/// Reads every Rust file of one directory tree.
fn collect(directory: &Path, prefix: &str, sources: &mut Vec<Source>) {
    let entries = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("{} must be readable: {error}", directory.display()));
    for entry in entries {
        let path = entry.expect("the directory entry must be readable").path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.is_dir() {
            collect(&path, &format!("{prefix}/{name}"), sources);
            continue;
        }
        // A `*_tests.rs` file and a `test_support.rs` file hold test code only,
        // and the harness compiles them behind `#[cfg(test)]`.
        if !name.ends_with(".rs") || name.ends_with("_tests.rs") || name == "test_support.rs" {
            continue;
        }
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} must be readable: {error}", path.display()));
        sources.push(Source {
            name: format!("{prefix}/{name}"),
            code: production_code(&text),
        });
    }
}

/// Returns the production code of one file.
///
/// The result holds no comment, no literal content, and no test-only item. All
/// code after a test-only item stays.
fn production_code(text: &str) -> String {
    let mut code = blank_prose(text);
    let mut from = 0;
    while let Some(found) = code[from..].find("#[") {
        let start = from + found;
        // The attribute ends at the bracket that closes `#[`.
        let end = item_end(&code, start + 1);
        let attribute: String = code[start..end]
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        if attribute.starts_with("#[cfg(test)]") || attribute.starts_with("#[cfg(all(test,") {
            code.replace_range(start..item_end(&code, end), "");
            from = start;
        } else {
            from = start + 2;
        }
    }
    code
}

/// Returns the offset behind the item, or behind the bracket group, at `start`.
///
/// An item ends with a `;`, with a `,`, or with its closing brace. It also ends
/// before a bracket that closes the enclosing item. A `[` at `start` ends with
/// its `]`. A comma between angle brackets ends the item early, which keeps more
/// code in the scan and never less.
fn item_end(code: &str, start: usize) -> usize {
    let bytes = code.as_bytes();
    let group = bytes.get(start) == Some(&b'[');
    let mut depth = 0_usize;
    for (offset, byte) in bytes.iter().enumerate().skip(start) {
        match byte {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => {
                if depth == 0 {
                    return offset;
                }
                depth -= 1;
                if depth == 0 && (group || *byte == b'}') {
                    return offset + 1;
                }
            }
            b';' | b',' if depth == 0 => return offset + 1,
            _ => {}
        }
    }
    code.len()
}

/// Removes every comment and empties every string and character literal.
///
/// A bracket inside prose or inside a literal must not move the end of an item.
fn blank_prose(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut rest = text;
    // Whether the previous character continues an identifier, so that an `r`
    // inside a name starts no raw string.
    let mut in_name = false;
    while let Some(first) = rest.chars().next() {
        let raw_hashes = rest
            .strip_prefix('r')
            .filter(|_| !in_name)
            .map(|tail| tail.len() - tail.trim_start_matches('#').len())
            .filter(|hashes| rest[1 + hashes..].starts_with('"'));
        let consumed = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            code.push(' ');
            block_comment_len(rest)
        } else if let Some(hashes) = raw_hashes {
            let close = format!("\"{}", "#".repeat(hashes));
            let body = 2 + hashes;
            code.push_str("\"\"");
            rest[body..]
                .find(&close)
                .map_or(rest.len(), |end| body + end + close.len())
        } else if first == '"' {
            code.push_str("\"\"");
            quoted_len(rest, '"')
        } else if first == '\'' && is_character_literal(rest) {
            code.push_str("''");
            quoted_len(rest, '\'')
        } else {
            code.push(first);
            first.len_utf8()
        };
        // A `b` or `c` prefix belongs to the literal, not to a name.
        in_name = (first.is_alphanumeric() && !matches!(first, 'b' | 'c')) || first == '_';
        rest = &rest[consumed..];
    }
    code
}

/// Returns the length of the block comment at the start of `text`.
///
/// Rust block comments nest.
fn block_comment_len(text: &str) -> usize {
    let mut depth = 0_usize;
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if rest.starts_with("/*") {
            depth += 1;
            offset += 2;
        } else if rest.starts_with("*/") {
            depth -= 1;
            offset += 2;
            if depth == 0 {
                return offset;
            }
        } else {
            offset += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    text.len()
}

/// Returns the length of the quoted literal at the start of `text`.
fn quoted_len(text: &str, quote: char) -> usize {
    let mut escaped = false;
    for (offset, character) in text.char_indices().skip(1) {
        if !escaped && character == quote {
            return offset + 1;
        }
        escaped = !escaped && character == '\\';
    }
    text.len()
}

/// Tells a character literal from a lifetime, both of which start with `'`.
fn is_character_literal(text: &str) -> bool {
    let mut characters = text.chars().skip(1);
    characters.next() == Some('\\') || characters.next() == Some('\'')
}

#[test]
fn the_scan_skips_test_only_items_and_nothing_else() {
    let text = r##"
        #[cfg(test)]
        #[derive(Debug)]
        struct Probe(TestOnlyOne);

        enum Action {
            #[cfg(test)]
            TestOnlyTwo,
            ProductionOne,
        }

        #[cfg(all(test, feature = "editor"))]
        fn helper<'a>(text: &'a str) -> &'a str {
            // }
            /* } /* } */ } */
            let braces = ('{', '}', '\'', b'}', "}\"}", r#"}"}"#, br"}");
            TestOnlyThree
        }

        fn production() {
            match action {
                #[cfg(test)]
                Action::TestOnlyTwo => {
                    TestOnlyFour
                }
                Action::ProductionOne => ProductionTwo,
            }
        }

        #[cfg(any(test, feature = "seam"))]
        fn seam() {
            ProductionThree
        }

        #[cfg(test)]
        mod tests;

        const LAST: &str = "TextOnly";
        /// ProseOnly
        fn last() {
            ProductionFour
        }
    "##;

    let code = production_code(text);

    for kept in [
        "ProductionOne",
        "ProductionTwo",
        "ProductionThree",
        "ProductionFour",
    ] {
        assert!(code.contains(kept), "the scan lost {kept}:\n{code}");
    }
    for dropped in ["TestOnly", "TextOnly", "ProseOnly", "mod tests"] {
        assert!(!code.contains(dropped), "the scan kept {dropped}:\n{code}");
    }
}

#[test]
fn only_the_kvim_preset_names_a_key_code() {
    for source in production_sources() {
        if source.name == BINDING_TABLE
            || source.name == SHARED_ADAPTER
            || source.name == DIALOG_ADAPTER
            || SESSION_OWNERS.contains(&source.name.as_str())
        {
            continue;
        }
        assert!(
            !source.code.contains("KeyCode::"),
            "{} names a key code, so it holds a second binding table. \
             Every key belongs to the shared registry in {BINDING_TABLE}.",
            source.name
        );
    }
}

#[test]
fn no_module_matches_the_chord_or_the_code_of_a_key() {
    for source in production_sources() {
        if source.name == SHARED_ADAPTER || source.name == DIALOG_ADAPTER {
            continue;
        }
        for marker in [".chord()", ".code()"] {
            assert!(
                !source.code.contains(marker),
                "{} reads `{marker}` of a key, so it classifies keys itself. \
                 The shared resolver of `kvim-keymap` owns that decision.",
                source.name
            );
        }
    }
}

#[test]
fn no_module_owns_a_second_pending_sequence() {
    for source in production_sources() {
        for marker in ["Vec<Key>", "[Key;"] {
            assert!(
                !source.code.contains(marker),
                "{} owns a key buffer, so it holds a second pending sequence. \
                 The shared resolver of `kvim-keymap` owns the only one.",
                source.name
            );
        }
    }
}

#[test]
fn exactly_one_adapter_declares_a_resolver() {
    let mut declared = Vec::new();
    for source in production_sources() {
        for line in source.code.lines() {
            let trimmed = line.trim_start();
            if (trimmed.starts_with("pub struct ") || trimmed.starts_with("struct "))
                && trimmed.contains("Resolver")
            {
                declared.push(source.name.clone());
            }
        }
    }
    assert_eq!(
        declared,
        vec![SHARED_ADAPTER.to_owned()],
        "only the standalone adapter may declare a resolver type, \
         because `kvim-keymap` owns the shared resolver"
    );
}
