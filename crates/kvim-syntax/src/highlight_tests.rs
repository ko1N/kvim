//! Tests of the span walk against the walk of `tree-sitter-highlight`.
//!
//! The span walk of this crate replaced the walk of that crate, which parses
//! the text again for each request. Both must report equal spans for every
//! bundled grammar, so the test keeps that crate as its reference.

use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

use super::*;
use crate::{NeverCancelled, bundled};

/// Returns the spans that `tree-sitter-highlight` reports for one fragment.
fn reference_spans(entry: &LanguageCatalogEntry, source: &str) -> Vec<HighlightSpan> {
    let grammar = entry.grammar();
    let mut configuration = HighlightConfiguration::new(
        (grammar.language)(),
        entry.id(),
        grammar.highlights_query,
        "",
        "",
    )
    .expect("the bundled query compiles");
    let disabled: Vec<String> = configuration
        .query
        .capture_names()
        .iter()
        .filter(|name| highlight_role(name, &[]).is_none() && !name.is_empty())
        .map(|name| (*name).to_owned())
        .collect();
    for name in &disabled {
        configuration.query.disable_capture(name);
    }
    let names: Vec<String> = configuration
        .names()
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    configuration.configure(&names);

    let bytes = source.as_bytes();
    let mut highlighter = Highlighter::new();
    let events = highlighter
        .highlight(&configuration, bytes, None, None, |_| None)
        .expect("the reference accepts the grammar");
    let mut spans = Vec::new();
    let mut active: Vec<usize> = Vec::new();
    let mut lines = LineCursor::default();
    for event in events {
        match event.expect("the reference reads the fragment") {
            HighlightEvent::HighlightStart(highlight) => active.push(highlight.0),
            HighlightEvent::HighlightEnd => {
                active.pop().expect("each end follows its start");
            }
            HighlightEvent::Source { start, end } => {
                let Some(role) = active.iter().rev().find_map(|index| {
                    names
                        .get(*index)
                        .and_then(|name| highlight_role(name, &bytes[start..end]))
                }) else {
                    continue;
                };
                assert!(
                    push_spans(bytes, &mut lines, start, end, role, &mut spans).is_ok(),
                    "the sample stays below the span bound"
                );
            }
        }
    }
    spans
}

/// Joins the spans of one line that touch and carry one role.
///
/// The two walks cut a range at different inner borders. The painted cells are
/// equal when the joined spans are equal.
fn joined(spans: &[HighlightSpan]) -> Vec<HighlightSpan> {
    let mut joined: Vec<HighlightSpan> = Vec::new();
    for span in spans {
        match joined.last_mut() {
            Some(last)
                if last.line == span.line
                    && last.role == span.role
                    && last.end_byte == span.start_byte =>
            {
                last.end_byte = span.end_byte;
            }
            _ => joined.push(*span),
        }
    }
    joined
}

/// One sample for each grammar. A grammar without a sample fails the test.
fn sample(id: &str) -> &'static str {
    match id {
        "asm" => {
            "; note\n.section .text\nmain:\n    mov rax, 1\n    add rax, [rbx+8]\n    jmp main\n"
        }
        "bash" => {
            "#!/bin/sh\n# note\nname=\"world\"\nif [ -n \"$name\" ]; then\n  echo \"hi ${name}\" | tr a-z A-Z\nfi\nfor i in 1 2; do printf '%s\\n' \"$i\"; done\nf() { return 0; }\n"
        }
        "c" => {
            "// note\n#include <stdio.h>\n#define MAX 10\nstruct point { int x; };\nstatic int add(int a, int b) { return a + b; }\nint main(void) {\n    const char *text = \"hi\\n\";\n    for (int i = 0; i < MAX; i++) { printf(\"%d\", add(i, 1)); }\n    return 0;\n}\n"
        }
        "cpp" => {
            "// note\n#include <vector>\nnamespace app {\ntemplate <typename T>\nclass Shape : public Base {\n  public:\n    explicit Shape(int size) : size_(size) {}\n    virtual int area() const { return size_ * 2; }\n  private:\n    int size_ = 0;\n};\n}\nint main() { auto s = app::Shape<int>(1); std::vector<int> v{1, 2}; return s.area() ? 0 : nullptr == NULL; }\n"
        }
        "css" => {
            "/* note */\n@media (min-width: 10px) {\n  .box > a:hover, #id[data-x=\"1\"] {\n    color: #fff;\n    margin: 0 auto !important;\n    width: calc(100% - 2px);\n  }\n}\n"
        }
        "fish" => {
            "# note\nfunction greet -a name\n    set -l text \"hi $name\"\n    if test -n \"$name\"\n        echo $text | string upper\n    else\n        return 1\n    end\nend\nfor i in (seq 3); greet $i; end\n"
        }
        "glsl" => {
            "// note\n#version 330 core\nuniform mat4 model;\nin vec3 position;\nout vec4 color;\nfloat scale(float x) { return x * 2.0; }\nvoid main() {\n    gl_Position = model * vec4(position, 1.0);\n    color = vec4(scale(0.5));\n}\n"
        }
        "go" => {
            "// note\npackage main\n\nimport \"fmt\"\n\ntype Shape struct{ Size int }\n\nfunc (s Shape) Area() int { return s.Size * 2 }\n\nfunc main() {\n\tvalues := []int{1, 2}\n\tfor i, v := range values {\n\t\tswitch v {\n\t\tcase 1:\n\t\t\tfmt.Println(i, \"one\", nil, true)\n\t\t}\n\t}\n}\n"
        }
        "html" => {
            "<!DOCTYPE html>\n<!-- note -->\n<html lang=\"en\">\n<head><title>T</title><style>a { color: red; }</style></head>\n<body class='x'><a href=\"#\">link</a><script>let a = 1;</script></body>\n</html>\n"
        }
        "javascript" => {
            "// note\nimport { a } from './a.js';\nconst value = 1;\nclass Shape extends Base {\n  constructor(size) { super(); this.size = size; }\n  get area() { return this.size * 2; }\n}\nfunction greet(name = 'x') { return `hi ${name}`; }\nexport default async () => { await greet(/re/g.test(\"s\") ? null : undefined); };\n"
        }
        "json" => {
            "{\n  \"name\": \"kvim\",\n  \"list\": [1, 2.5, true, false, null],\n  \"nested\": { \"a\\n\": \"b\" }\n}\n"
        }
        "lua" => {
            "-- note\nlocal M = {}\nfunction M.greet(name)\n  local text = \"hi \" .. name\n  if name == nil then return false end\n  for i = 1, 3 do print(i, text) end\n  return { a = 1, [\"b\"] = 2 }\nend\nreturn M\n"
        }
        "markdown" => {
            "# Title\n\nSome *text* with `code` and a [link](http://x).\n\n- item one\n- item two\n\n```rust\nfn main() {}\n```\n\n> quote\n\n## Second\n\n1. first\n"
        }
        "nix" => {
            "# note\n{ pkgs ? import <nixpkgs> { }, ... }:\nlet\n  value = 1;\n  text = \"hi ${toString value}\";\nin\npkgs.mkShell {\n  inherit value;\n  packages = with pkgs; [ rustc ];\n  path = ./file.nix;\n  flag = if value == 1 then true else null;\n}\n"
        }
        "python" => {
            "# note\nimport os\nfrom typing import List\n\nclass Shape(Base):\n    \"\"\"Doc.\"\"\"\n    def __init__(self, size: int = 1) -> None:\n        self.size = size\n\n    @property\n    def area(self) -> int:\n        return self.size * 2\n\ndef main(values: List[int]):\n    for i in values:\n        if i is None or not i:\n            print(f\"x {i}\", os.sep)\n    return lambda x: x + 1.5\n"
        }
        "rust" => include_str!("highlight.rs"),
        "scss" => {
            "// note\n@use 'base';\n$size: 10px;\n@mixin box($w) { width: $w; }\n.box {\n  @include box($size * 2);\n  &:hover { color: #fff; }\n  .inner { margin: 0 auto; }\n}\n"
        }
        "sql" => {
            "-- note\nCREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);\nSELECT u.id, COUNT(*) AS total FROM users u WHERE u.name = 'x' AND u.id > 1.5 GROUP BY u.id ORDER BY total DESC LIMIT 10;\nINSERT INTO users (id, name) VALUES (1, NULL);\n"
        }
        "terraform" => {
            "# note\nvariable \"size\" {\n  type    = number\n  default = 1\n}\nresource \"aws_instance\" \"web\" {\n  count = var.size > 0 ? 1 : 0\n  tags  = { Name = \"web-${var.size}\" }\n  list  = [for s in var.names : upper(s)]\n}\n"
        }
        "toml" => {
            "# note\n[package]\nname = \"kvim\"\nversion = \"0.1.0\"\nlist = [1, 2.5, true]\ndate = 2024-01-01\n\n[[bin]]\npath = 'src/main.rs'\ninline = { a = 1 }\n"
        }
        "tsx" => {
            "// note\nimport React from 'react';\ninterface Props { name: string; size?: number }\nexport const Box: React.FC<Props> = ({ name, size = 1 }) => {\n  const [value, setValue] = React.useState<number>(0);\n  return <div className=\"box\" onClick={() => setValue(value + size)}>{name}</div>;\n};\n"
        }
        "typescript" => {
            "// note\nimport { a } from './a';\ntype Id = string | number;\nenum Kind { A, B }\ninterface Shape<T> { size: T; area(): number }\nexport class Box implements Shape<number> {\n  private readonly size: number = 1;\n  area(): number { return this.size * 2; }\n}\nfunction greet(name?: Id): asserts name is string { throw new Error(`no ${name}`); }\n"
        }
        "xml" => {
            "<?xml version=\"1.0\"?>\n<!-- note -->\n<root xmlns:a=\"urn:a\">\n  <a:item id=\"1\">text &amp; more</a:item>\n  <![CDATA[raw]]>\n  <empty/>\n</root>\n"
        }
        "yaml" => {
            "# note\nname: kvim\nlist:\n  - 1\n  - 2.5\n  - true\n  - null\nnested: { a: \"b\", c: 'd' }\nanchor: &x value\nalias: *x\ntext: |\n  block\n"
        }
        "zig" => {
            "// note\nconst std = @import(\"std\");\nconst Shape = struct { size: u8 = 1 };\npub fn main() !void {\n    var value: u8 = 1;\n    if (value == 1) {\n        value += 2;\n    }\n    for ([_]u8{ 1, 2 }) |item| std.debug.print(\"{d}\\n\", .{item});\n    return error.Fail;\n}\n"
        }
        other => panic!("the grammar {other} needs a sample in this test"),
    }
}

#[test]
fn the_span_walk_equals_the_reference_walk_for_every_bundled_grammar() {
    let mut highlighter = SyntaxHighlighter::new();
    for entry in bundled() {
        let source = sample(entry.id());
        let highlighted = highlighter
            .highlight(entry, source, &NeverCancelled)
            .expect("the sample is highlighted");
        assert!(
            !highlighted.spans().is_empty(),
            "the {} sample has spans",
            entry.id()
        );
        let ours = joined(highlighted.spans());
        let reference = joined(&reference_spans(entry, source));
        if let Some(index) = (0..ours.len().max(reference.len()))
            .find(|index| ours.get(*index) != reference.get(*index))
        {
            panic!(
                "{}: span {index} is {:?}, and the reference has {:?}",
                entry.id(),
                ours.get(index),
                reference.get(index)
            );
        }
    }
}

#[cfg(feature = "grammar-rust")]
#[test]
fn a_highlight_of_a_parsed_tree_equals_the_highlight_of_the_text() {
    let entry = crate::language("rust").expect("the test build enables the Rust feature");
    let source = include_str!("highlight.rs");
    let tree = parse(entry, source, &NeverCancelled).expect("the parser returns a tree");

    let mut highlighter = SyntaxHighlighter::new();
    let from_tree = highlighter
        .highlight_tree(entry, &tree, source, &NeverCancelled)
        .expect("the walk needs no parse");
    let from_text = highlighter
        .highlight(entry, source, &NeverCancelled)
        .expect("the source is highlighted");
    assert_eq!(from_tree, from_text);

    // The walk asks the signal, so a cancelled request stops.
    assert_eq!(
        highlighter.highlight_tree(entry, &tree, source, &|| true),
        Err(HighlightFailure::Cancelled)
    );
}

#[test]
fn a_walk_of_some_lines_equals_those_lines_of_the_complete_walk_for_every_bundled_grammar() {
    let mut highlighter = SyntaxHighlighter::new();
    for entry in bundled() {
        let source = sample(entry.id());
        let tree = parse(entry, source, &NeverCancelled).expect("the parser returns a tree");
        let whole = highlighter
            .highlight_tree(entry, &tree, source, &NeverCancelled)
            .expect("the sample is highlighted");
        let line_count = u32::try_from(source.lines().count()).expect("the sample is small");
        // Every window of one, two, and five lines, and one past the end.
        for width in [1, 2, 5] {
            for first in 0..=line_count {
                let lines = first..first + width;
                let shown = highlighter
                    .highlight_tree_lines(entry, &tree, source, lines.clone(), &NeverCancelled)
                    .expect("the window is highlighted");
                let expected: Vec<HighlightSpan> = whole
                    .spans()
                    .iter()
                    .filter(|span| lines.contains(&span.line))
                    .copied()
                    .collect();
                assert_eq!(
                    joined(shown.spans()),
                    joined(&expected),
                    "{}: the spans of the lines {lines:?}",
                    entry.id()
                );
                let errors: Vec<SyntaxError> = whole
                    .errors()
                    .iter()
                    .filter(|error| lines.contains(&error.line))
                    .copied()
                    .collect();
                assert_eq!(shown.errors(), errors.as_slice());
            }
        }
    }
}

#[test]
fn an_empty_line_range_answers_no_span() {
    assert!(Window::of_lines("a\nb\n", 1..1).is_none());
    assert!(Window::of_lines("a\nb\n", 2..3).is_none());
    let window = Window::of_lines("a\nb\nc", 1..2).expect("the second line exists");
    assert_eq!((window.start, window.end, window.line), (2, 4, 1));
    let last = Window::of_lines("a\nb\nc", 2..9).expect("the third line exists");
    assert_eq!((last.start, last.end, last.line), (4, 5, 2));
}
