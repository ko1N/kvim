//! Behavior tests for the language registry and the Tree-sitter adapters.

use std::ffi::OsString;
use std::num::NonZeroU8;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    DiagnosticsRegistry, LANGUAGE_ROOT_MARKERS_MAX, LANGUAGE_SERVERS_MAX,
    LanguageServerDeclaration, LanguageServiceProfile, ServerFormatting,
};
use kvim_core::{EditTransaction, TextBuffer, TextChange};
use kvim_lsp::{CompletionPolicy, DocumentPosition, SourceSpan, TextEdit};
use kvim_runtime::{
    OutputBound, ProcessOutput, PublicationGate, RequestSlot, Runtime, RuntimeLimits,
};
use kvim_settings::LanguageSettings;

use super::formatter::declaration_is_valid;
use crate::server::declarations_are_valid;
use kvim_syntax::NeverCancelled;

use super::{
    ANALYSIS_DEADLINE, ANALYSIS_DEPTH_MAX, ANALYSIS_HIGHLIGHT_SPANS_MAX, ANALYSIS_SOURCE_BYTES_MAX,
    ANALYSIS_SOURCE_LINES_MAX, Analysis, AnalysisError, AnalysisInput, BoundMeasure, BufferSyntax,
    CommentStyle, FORMATTER_ARGS_MAX, FORMATTER_OUTPUT_BYTES_MAX, FormatEdits, FormattedDocument,
    FormatterArgument, FormatterDeclaration, FormatterFailure, FormatterFault, FormatterRequest,
    Grammar, HighlightLimits, IndentRule, IndentScope, JsonAdapter, LanguageAdapter,
    LanguageCatalogEntry, LanguageFormatter, LanguageRegistry, MarkdownAdapter, NixAdapter,
    Publication, RegistryError, RustAdapter, SyntaxHighlighter, SyntaxRole, SyntaxTree,
    buffer_position, buffer_span, document_position,
};

/// The node kind that a test adapter indents.
const TEST_INDENT_SCOPES: [IndentScope; 1] = [IndentScope::whole("block")];

/// The number of columns that one indent level takes in a test adapter.
///
/// The value matches the four-column default of the settings, so no test
/// measures a language convention of its own.
const TEST_INDENT_WIDTH: NonZeroU8 = NonZeroU8::new(4).expect("the literal 4 is not zero");

/// A second adapter that proves the multi-language seam.
///
/// The adapter supplies its own extension, its own comment token, and its own
/// indent rule. It reuses the bundled grammar, because this release adds no
/// second grammar. Nothing above the trait changes for it.
#[derive(Clone, Copy, Debug)]
struct SecondAdapter;

/// The extensions of the second language.
static SECOND_EXTENSIONS: [&str; 1] = ["kv"];

/// The catalog entry of the second language.
static SECOND_CATALOG: LanguageCatalogEntry = LanguageCatalogEntry::new("second", second_grammar);
static SECOND_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("second", "1", &["second"], &SECOND_EXTENSIONS, &[], &[]);

/// Returns the grammar of the second language.
///
/// The language reuses the bundled Rust grammar, because this release adds no
/// second grammar.
fn second_grammar() -> Grammar {
    RustAdapter::new().grammar()
}

impl LanguageAdapter for SecondAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        &SECOND_CATALOG
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        &SECOND_PROFILE
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(Some("#"), None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &TEST_INDENT_SCOPES,
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &['}'],
        }
    }
}

static FIRST_RUST: RustAdapter = RustAdapter::new();
static SECOND_RUST: RustAdapter = RustAdapter::new();
static SECOND: SecondAdapter = SecondAdapter;

/// One registry that serves two languages.
static TWO_LANGUAGES: [&dyn LanguageAdapter; 2] = [&FIRST_RUST, &SECOND];

/// One registry whose two adapters claim the same paths.
static AMBIGUOUS: [&dyn LanguageAdapter; 2] = [&FIRST_RUST, &SECOND_RUST];

#[derive(Clone, Copy)]
struct InvalidAdapter {
    catalog: &'static LanguageCatalogEntry,
    profile: &'static LanguageServiceProfile,
    formatter: Option<&'static FormatterDeclaration>,
}

impl LanguageAdapter for InvalidAdapter {
    fn catalog(&self) -> &'static LanguageCatalogEntry {
        self.catalog
    }

    fn service_profile(&self) -> &'static LanguageServiceProfile {
        self.profile
    }

    fn comment(&self) -> CommentStyle {
        CommentStyle::new(None, None)
    }

    fn indent_rule(&self) -> IndentRule {
        IndentRule {
            scopes: &[],
            width: TEST_INDENT_WIDTH,
            closing_delimiters: &[],
        }
    }

    fn external_formatter(&self) -> Option<&'static FormatterDeclaration> {
        self.formatter
    }
}

fn no_options(_: LanguageSettings) -> serde_json::Value {
    serde_json::Value::Null
}

static INVALID_CATALOG: LanguageCatalogEntry = LanguageCatalogEntry::new("invalid", second_grammar);
static DUPLICATE_ALIAS_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid", "INVALID"], &[], &[], &[]);
static VALID_INVALID_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid"], &[], &[], &[]);
static SERVER: LanguageServerDeclaration = LanguageServerDeclaration {
    id: "server",
    program: "server",
    args: &[],
    language_id: "invalid",
    formatting: ServerFormatting::Disabled,
    diagnostics_completion: CompletionPolicy::Unsupported,
    root_markers: &[],
    initialization_options: no_options,
    workspace_settings: None,
};
static DUPLICATE_SERVERS: [LanguageServerDeclaration; 2] = [SERVER, SERVER];
static DUPLICATE_SERVER_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid"], &[], &[], &DUPLICATE_SERVERS);
static FORMAT_SERVERS: [LanguageServerDeclaration; 2] = [
    LanguageServerDeclaration {
        formatting: ServerFormatting::Enabled,
        ..SERVER
    },
    LanguageServerDeclaration {
        id: "other",
        formatting: ServerFormatting::Enabled,
        ..SERVER
    },
];
static FORMAT_SERVER_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid"], &[], &[], &FORMAT_SERVERS);
static TOO_MANY_SERVERS: [LanguageServerDeclaration; LANGUAGE_SERVERS_MAX + 1] =
    [SERVER; LANGUAGE_SERVERS_MAX + 1];
static TOO_MANY_SERVER_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid"], &[], &[], &TOO_MANY_SERVERS);
static BAD_MARKER_SERVER: [LanguageServerDeclaration; 1] = [LanguageServerDeclaration {
    root_markers: &["../escape"],
    ..SERVER
}];
static BAD_MARKER_PROFILE: LanguageServiceProfile =
    LanguageServiceProfile::new("invalid", "1", &["invalid"], &[], &[], &BAD_MARKER_SERVER);
static BAD_FORMATTER: FormatterDeclaration = FormatterDeclaration {
    program: "",
    args: &[],
};

static DUPLICATE_ALIAS_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &DUPLICATE_ALIAS_PROFILE,
    formatter: None,
};
static DUPLICATE_SERVER_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &DUPLICATE_SERVER_PROFILE,
    formatter: None,
};
static FORMAT_SERVER_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &FORMAT_SERVER_PROFILE,
    formatter: None,
};
static TOO_MANY_SERVER_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &TOO_MANY_SERVER_PROFILE,
    formatter: None,
};
static BAD_MARKER_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &BAD_MARKER_PROFILE,
    formatter: None,
};
static BAD_FORMATTER_ADAPTER: InvalidAdapter = InvalidAdapter {
    catalog: &INVALID_CATALOG,
    profile: &VALID_INVALID_PROFILE,
    formatter: Some(&BAD_FORMATTER),
};

/// Returns the adapter that the registry selects for a Rust path.
fn rust() -> &'static dyn LanguageAdapter {
    LanguageRegistry::first_release()
        .adapter(Path::new("src/main.rs"))
        .expect("the Rust adapter owns a .rs path")
}

fn buffer(text: &str) -> TextBuffer {
    TextBuffer::from_text(text, kvim_core::BufferBytesMax::default())
        .expect("the test text is small")
}

/// Analyzes one buffer without a previous tree.
fn analyze(buffer: &TextBuffer) -> Analysis {
    let input = AnalysisInput::new(buffer.version(), Arc::from(buffer.to_string()));
    rust()
        .analyze(
            &input,
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the test source stays inside every bound")
}

/// Analyzes one source text and returns the typed failure.
fn analysis_error(source: &str) -> AnalysisError {
    let input = AnalysisInput::new(buffer("").version(), Arc::from(source));
    match rust().analyze(
        &input,
        &mut SyntaxHighlighter::new(),
        &CancellationToken::new(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("the test source must pass one bound"),
    }
}

/// Analyzes one source with the adapter that the registry selects for a path.
fn analyze_path(path: &str, source: &str) -> Analysis {
    let text = buffer(source);
    let input = AnalysisInput::new(text.version(), Arc::from(text.to_string()));
    LanguageRegistry::first_release()
        .adapter(Path::new(path))
        .expect("the registry serves the path")
        .analyze(
            &input,
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the test source stays inside every bound")
}

/// Returns the roles of one line, in ascending byte order.
fn roles(analysis: &Analysis, line: u32) -> Vec<SyntaxRole> {
    analysis
        .highlights()
        .iter()
        .filter(|span| span.line == line)
        .map(|span| span.role)
        .collect()
}

/// Inserts text at one character position and returns the moved tree.
fn insert(buffer: &mut TextBuffer, tree: &SyntaxTree, at: usize, text: &str) -> SyntaxTree {
    let at = buffer.char_position(at).expect("the position exists");
    let transaction = EditTransaction::single(at, TextChange::insert(at, text));
    let moved = tree.clone().edited(buffer, &transaction);
    buffer.apply(transaction).expect("the position fits");
    moved
}

#[test]
fn only_an_adapter_selects_a_path() {
    let registry = LanguageRegistry::first_release();

    assert_eq!(
        registry.adapter(Path::new("src/main.rs")).unwrap().id(),
        "rust"
    );
    // Only a registered language reaches an adapter, and the extension match
    // is case-sensitive.
    for path in ["src/main.RS", "notes.txt", "rs"] {
        assert_eq!(
            registry.adapter(Path::new(path)).err(),
            Some(AnalysisError::UnsupportedPath),
            "{path} belongs to no adapter"
        );
    }
}

#[test]
fn the_rust_adapter_reports_its_comment_token() {
    assert_eq!(RustAdapter::new().comment().line_token(), Some("//"));
}

#[test]
fn rust_source_produces_terminal_independent_roles() {
    let analysis = analyze(&buffer("// note\nfn main() {\n    let value = 1;\n}\n"));

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Function));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Number));
    // Every span stays inside the line that carries it.
    for span in analysis.highlights() {
        assert!(span.start_byte < span.end_byte, "{span:?} is empty");
    }
}

#[test]
fn an_incremental_reparse_reuses_the_unchanged_part_of_the_tree() {
    let mut text = buffer("fn first() {}\nfn second() {\n}\n");
    let first = analyze(&text);
    let unchanged = first
        .tree()
        .0
        .root_node()
        .child(0)
        .expect("the source holds two items")
        .id();

    // The change belongs to the second item, so the first item stays valid.
    let moved = insert(&mut text, first.tree(), 28, "    let value = 1;\n");
    let source: Arc<str> = Arc::from(text.to_string());
    let incremental = rust()
        .analyze(
            &AnalysisInput::new(text.version(), Arc::clone(&source)).reusing(moved),
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the source stays inside every bound");
    let complete = rust()
        .analyze(
            &AnalysisInput::new(text.version(), source),
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the source stays inside every bound");

    assert_eq!(
        incremental.tree().0.root_node().child(0).unwrap().id(),
        unchanged,
        "the reparse kept the node of the unchanged first item"
    );
    assert_ne!(
        complete.tree().0.root_node().child(0).unwrap().id(),
        unchanged,
        "a complete reparse builds every node again"
    );
    assert_eq!(incremental.highlights(), complete.highlights());
}

#[test]
fn one_analysis_parses_its_text_one_time() {
    // The node of the first item keeps its identity only while no second
    // parse builds the tree again, so the highlight read the reused tree
    // (LANG-15). The spans prove that the highlight ran.
    let mut text = buffer("fn first() {}\nfn second() {\n}\n");
    let first = analyze(&text);
    let moved = insert(&mut text, first.tree(), 28, "    let value = 1;\n");
    let reused = moved.0.root_node().child(0).expect("two items").id();
    let analysis = rust()
        .analyze(
            &AnalysisInput::new(text.version(), Arc::from(text.to_string())).reusing(moved),
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the source stays inside every bound");
    assert_eq!(analysis.tree().0.root_node().child(0).unwrap().id(), reused);
    assert!(
        analysis
            .highlights()
            .iter()
            .any(|span| span.line == 2 && span.role == SyntaxRole::Number),
        "the inserted line has its spans: {:?}",
        analysis.highlights()
    );
}

#[test]
fn malformed_syntax_still_produces_spans() {
    let analysis = analyze(&buffer("fn main( {\n    let = ;\n}\n"));

    assert!(
        analysis.highlights().iter().any(|span| span.line == 0),
        "a broken signature keeps its keyword span"
    );
    assert!(analysis.highlights().iter().any(|span| span.line == 1));
}

#[test]
fn a_span_of_a_multibyte_line_keeps_character_boundaries() {
    let text = "let name = \"日本語\";\nlet wide = '漢';\n";
    let analysis = analyze(&buffer(text));
    let lines: Vec<&str> = text.lines().collect();

    let mut found = 0;
    for span in analysis.highlights() {
        let line = lines[span.line as usize];
        let start = span.start_byte as usize;
        let end = span.end_byte as usize;
        assert!(end <= line.len(), "{span:?} leaves its line");
        assert!(
            line.is_char_boundary(start) && line.is_char_boundary(end),
            "{span:?} splits a character"
        );
        if span.role == SyntaxRole::String {
            found += 1;
        }
    }
    assert!(found > 0, "the multi-byte string keeps its role");
}

#[test]
fn the_indent_level_follows_the_syntax_tree() {
    let source = "fn main() {\n    if true {\n        let value = 1;\n    }\n}\n";
    let text = buffer(source);
    let analysis = analyze(&text);
    let byte = |needle: &str| source.find(needle).expect("the test source holds the text");

    // A new line at the end of the signature line enters the function block.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    // A new line inside the nested block gains the second level.
    assert_eq!(
        analysis.indent_level(byte("\n        let")).unwrap().get(),
        2
    );
    // A new line before a closing delimiter loses one level again.
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(byte("}\n") + 4).unwrap().get(), 0);
    // A position outside every block takes no indent.
    assert_eq!(analysis.indent_level(0).unwrap().get(), 0);
}

#[test]
fn an_indent_query_outside_the_source_is_rejected() {
    let analysis = analyze(&buffer("fn main() {}\n"));

    assert_eq!(
        analysis.indent_level(1024).unwrap_err(),
        AnalysisError::MalformedOutput
    );
}

#[test]
fn a_deeper_tree_than_the_depth_bound_is_rejected() {
    let nesting = ANALYSIS_DEPTH_MAX + 8;
    let source = format!(
        "fn main() {}{}{}\n",
        "{".repeat(nesting),
        "}".repeat(nesting),
        "}"
    );
    let analysis = analyze(&buffer(&source));

    let deepest = source.rfind('{').expect("the source holds braces") + 1;
    assert!(matches!(
        analysis.indent_level(deepest),
        Err(AnalysisError::Bounds {
            measure: BoundMeasure::Depth,
            ..
        })
    ));
}

#[test]
fn an_oversized_source_is_rejected_before_the_parse() {
    let source = "a".repeat(ANALYSIS_SOURCE_BYTES_MAX + 1);

    assert!(matches!(
        analysis_error(&source),
        AnalysisError::Bounds {
            measure: BoundMeasure::Bytes,
            limit: ANALYSIS_SOURCE_BYTES_MAX,
            ..
        }
    ));
}

#[test]
fn a_source_with_too_many_lines_is_rejected_before_the_parse() {
    let source = "\n".repeat(ANALYSIS_SOURCE_LINES_MAX + 1);

    assert!(matches!(
        analysis_error(&source),
        AnalysisError::Bounds {
            measure: BoundMeasure::Lines,
            limit: ANALYSIS_SOURCE_LINES_MAX,
            ..
        }
    ));
}

/// Returns a dense literal list of one element count.
///
/// The Rust query captures the literal and the delimiter of each element, so
/// one element produces two spans. That result is the densest measured density
/// of one span for each source byte, so the source stays far below the byte
/// bound, the line bound, and the node bound.
fn dense_list(elements: usize) -> String {
    format!("static VALUES: [u8; 1] = [{}];\n", "1,".repeat(elements))
}

#[test]
fn a_source_with_too_many_spans_is_rejected_as_a_complete_result() {
    let source = dense_list(ANALYSIS_HIGHLIGHT_SPANS_MAX / 2 + 1024);

    assert!(matches!(
        analysis_error(&source),
        AnalysisError::Bounds {
            measure: BoundMeasure::HighlightSpans,
            limit: ANALYSIS_HIGHLIGHT_SPANS_MAX,
            ..
        }
    ));
}

#[test]
fn a_source_above_the_first_span_bound_keeps_its_highlighting() {
    // The first bound of 100000 spans made three real files above 1.6 MiB
    // render plain text. A denser result now returns a complete analysis.
    let first_bound = 100_000;
    let analysis = analyze(&buffer(&dense_list(first_bound)));

    assert!(
        analysis.highlights().len() > first_bound,
        "the analysis publishes more spans than the first bound allowed"
    );
}

#[test]
fn a_cancelled_request_returns_no_result() {
    let text = buffer("fn main() {}\n");
    let input = AnalysisInput::new(text.version(), Arc::from(text.to_string()));
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert_eq!(
        rust()
            .analyze(&input, &mut SyntaxHighlighter::new(), &cancellation)
            .unwrap_err(),
        AnalysisError::Cancelled
    );
}

#[test]
fn an_obsolete_result_never_enters_the_cache() {
    let mut text = buffer("fn main() {}\n");
    let stale = analyze(&text);
    let at = text.char_position(0).expect("the position exists");
    text.apply(EditTransaction::single(
        at,
        TextChange::insert(at, "// note\n"),
    ))
    .expect("the position fits");
    let mut syntax = BufferSyntax::new();

    assert_eq!(
        syntax.accept(text.version(), stale),
        Publication::Rejected,
        "a result for an older buffer version is obsolete"
    );
    assert!(syntax.analysis().is_none());
    assert!(syntax.highlights().is_empty());
    assert!(syntax.indent_level(text.version(), 0).is_none());

    let current = analyze(&text);
    assert_eq!(
        syntax.accept(text.version(), current),
        Publication::Accepted
    );
    assert!(!syntax.highlights().is_empty());
}

#[test]
fn an_indent_query_answers_only_for_the_current_buffer_version() {
    let mut text = buffer("fn main() {\n}\n");
    let mut syntax = BufferSyntax::new();
    let analysis = analyze(&text);
    assert_eq!(
        syntax.accept(text.version(), analysis),
        Publication::Accepted
    );
    assert_eq!(syntax.indent_level(text.version(), 11).unwrap().get(), 1);

    let at = text.char_position(11).expect("the position exists");
    text.apply(EditTransaction::single(
        at,
        TextChange::insert(at, "\n    "),
    ))
    .expect("the position fits");

    // The accepted result belongs to the previous version, so the editor uses
    // the fallback rule instead of waiting for the next parse.
    assert!(syntax.indent_level(text.version(), 11).is_none());
    // Decoration keeps the previous spans while the next analysis runs.
    assert!(!syntax.highlights().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_worker_service_runs_one_analysis_off_the_event_loop() {
    let text = buffer("fn main() {\n    let value = 1;\n}\n");
    let input = AnalysisInput::new(text.version(), Arc::from(text.to_string()));
    let adapter = rust();
    let limits = RuntimeLimits::new(1, 1).expect("the literal limits are not zero");
    let (runtime, mut events) = Runtime::with_limits(limits);
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());

    runtime
        .submit_worker(request, ANALYSIS_DEADLINE, move |cancellation| {
            adapter.analyze(&input, &mut SyntaxHighlighter::new(), &cancellation)
        })
        .expect("the worker service holds one free permit");
    let event = events
        .recv()
        .await
        .expect("the request produces one result");

    let analysis = event
        .result
        .expect("the worker finished inside the deadline")
        .expect("the source stays inside every bound");
    assert!(!analysis.highlights().is_empty());
    assert_eq!(analysis.version(), text.version());
    runtime.shutdown().await;
}

#[test]
fn a_second_adapter_adds_a_language_without_a_change_above_the_trait() {
    let registry = LanguageRegistry::new(&TWO_LANGUAGES).expect("the test registry is valid");

    let second = registry
        .adapter(Path::new("notes.kv"))
        .expect("the second adapter owns the extension");
    assert_eq!(second.id(), "second");
    assert_eq!(second.comment().line_token(), Some("#"));
    assert_eq!(second.comment().block(), None);
    assert_eq!(
        registry.adapter(Path::new("main.rs")).unwrap().id(),
        "rust",
        "the Rust adapter keeps its own paths"
    );

    // The analysis reads adapter data only, so the second language reaches the
    // same parse, the same bounds, and the same roles.
    let text = buffer("fn main() {\n}\n");
    let input = AnalysisInput::new(text.version(), Arc::from(text.to_string()));
    let analysis = second
        .analyze(
            &input,
            &mut SyntaxHighlighter::new(),
            &CancellationToken::new(),
        )
        .expect("the source stays inside every bound");
    assert!(!analysis.highlights().is_empty());
    assert_eq!(analysis.indent_level(11).unwrap().get(), 1);
}

#[test]
fn two_adapters_that_claim_one_path_are_an_ambiguous_failure() {
    assert!(matches!(
        LanguageRegistry::new(&AMBIGUOUS),
        Err(RegistryError::DuplicateLanguageName { .. })
    ));
}

#[test]
fn registry_rejects_duplicate_aliases_inside_one_adapter() {
    static ADAPTERS: [&dyn LanguageAdapter; 1] = [&DUPLICATE_ALIAS_ADAPTER];
    assert!(matches!(
        LanguageRegistry::new(&ADAPTERS),
        Err(RegistryError::DuplicateLanguageName { .. })
    ));
}

#[test]
fn registry_rejects_invalid_server_declarations() {
    for adapter in [
        &DUPLICATE_SERVER_ADAPTER,
        &FORMAT_SERVER_ADAPTER,
        &TOO_MANY_SERVER_ADAPTER,
    ] {
        let adapters: &'static [&'static dyn LanguageAdapter] =
            Box::leak(Box::new([adapter as &dyn LanguageAdapter]));
        assert!(matches!(
            LanguageRegistry::new(adapters),
            Err(RegistryError::InvalidServers { .. })
        ));
    }
}

#[test]
fn registry_rejects_invalid_root_markers_and_external_formatters() {
    static MARKERS: [&dyn LanguageAdapter; 1] = [&BAD_MARKER_ADAPTER];
    static FORMATTERS: [&dyn LanguageAdapter; 1] = [&BAD_FORMATTER_ADAPTER];
    assert!(matches!(
        LanguageRegistry::new(&MARKERS),
        Err(RegistryError::InvalidServers { .. } | RegistryError::InvalidRootMarker { .. })
    ));
    assert!(matches!(
        LanguageRegistry::new(&FORMATTERS),
        Err(RegistryError::InvalidFormatter { .. })
    ));
}

#[test]
fn every_registered_extension_selects_its_adapter() {
    let registry = LanguageRegistry::first_release();

    for (path, id) in [
        ("boot.S", "asm"),
        ("boot.s", "asm"),
        ("Cargo.toml", "toml"),
        ("cmd/main.go", "go"),
        ("home/.bashrc", "bash"),
        ("functions/greet.fish", "fish"),
        ("plugin/init.lua", "lua"),
        ("scripts/build.bash", "bash"),
        ("scripts/build.sh", "bash"),
        ("src/api.pyi", "python"),
        ("src/main.py", "python"),
        ("docs/notes.markdown", "markdown"),
        ("flake.nix", "nix"),
        ("include/api.h", "c"),
        ("include/api.hpp", "cpp"),
        ("package.json", "json"),
        ("README.md", "markdown"),
        ("shaders/light.frag", "glsl"),
        ("src/main.c", "c"),
        ("src/main.cpp", "cpp"),
        ("src/main.rs", "rust"),
        ("src/main.zig", "zig"),
    ] {
        assert_eq!(
            registry
                .adapter(Path::new(path))
                .map(LanguageAdapter::id)
                .ok(),
            Some(id),
            "{path} belongs to the {id} adapter"
        );
    }
}

#[test]
fn every_registered_adapter_declares_a_valid_server_table() {
    let profiles = DiagnosticsRegistry::first_release();
    for adapter in LanguageRegistry::first_release().adapters() {
        let id = adapter.id();
        let profile = profiles
            .profile_of_language(id)
            .expect("each enabled editor adapter delegates to a built-in service profile");
        assert_eq!(
            adapter.service_profile().id(),
            profile.id(),
            "the {id} adapter delegates to the validated built-in profile"
        );
        assert_eq!(adapter.language_names(), profile.language_names());
        assert_eq!(adapter.service_profile().extensions(), profile.extensions());
        assert_eq!(adapter.service_profile().file_names(), profile.file_names());
        assert!(
            std::ptr::eq(adapter.language_servers(), profile.language_servers()),
            "the {id} adapter delegates its server table to the validated built-in profile"
        );
        assert!(
            declarations_are_valid(adapter.language_servers()),
            "the {id} adapter declares at most {LANGUAGE_SERVERS_MAX} servers, names each \
             identifier once, carries at most one formatting server, and names at most \
             {LANGUAGE_ROOT_MARKERS_MAX} valid root markers for each server",
        );
        assert!(
            adapter
                .language_servers()
                .iter()
                .filter(|declaration| declaration.formatting == ServerFormatting::Enabled)
                .count()
                <= 1,
            "the {id} adapter names at most one server that formats its buffers",
        );
    }
}

#[test]
fn every_registered_adapter_highlights_through_its_catalog_entry() {
    // One highlighter serves every adapter of the registry, so this sweep
    // proves that each grammar of the build still compiles and that the shared
    // cache keeps one compiled query for each language.
    let mut highlighter = SyntaxHighlighter::new();
    let adapters = LanguageRegistry::first_release().adapters();
    for adapter in adapters {
        let entry = adapter.catalog();
        let id = entry.id();
        assert_eq!(
            id,
            adapter.id(),
            "the {id} adapter and its catalog entry answer to one identifier",
        );
        // Every grammar reads an empty fragment, so the sweep compiles the
        // query of each language without depending on its syntax.
        highlighter
            .highlight(entry, "", &HighlightLimits::default(), &NeverCancelled)
            .unwrap_or_else(|failure| {
                panic!("the {id} grammar compiles its highlight query: {failure}")
            });
    }
    assert_eq!(
        highlighter.cached_languages(),
        adapters.len(),
        "the shared cache keeps one compiled query for each registered language",
    );
}

#[test]
fn no_two_adapters_of_the_registry_claim_one_lookup_key() {
    let registry = LanguageRegistry::first_release();

    // Two adapters that claim one key make every path of that key an ambiguous
    // failure, which leaves the buffer without highlighting, without a server,
    // and without a formatter. The probe reads the real selection path, so it
    // covers the extension key and the file name key together.
    for adapter in registry.adapters() {
        let id = adapter.id();
        for extension in adapter.extensions() {
            let path = format!("probe.{extension}");
            assert_eq!(
                registry
                    .adapter(Path::new(&path))
                    .map(LanguageAdapter::id)
                    .ok(),
                Some(id),
                "the {id} adapter owns the .{extension} extension alone",
            );
        }
        for name in adapter.file_names() {
            assert_eq!(
                registry
                    .adapter(Path::new(name))
                    .map(LanguageAdapter::id)
                    .ok(),
                Some(id),
                "the {id} adapter owns the {name} file name alone",
            );
        }
        for name in adapter.language_names() {
            assert_eq!(
                *name,
                name.to_ascii_lowercase(),
                "the {id} adapter declares every language name in lower case, which the folding match assumes",
            );
            assert_eq!(
                registry.adapter_of_language(name).map(LanguageAdapter::id),
                Some(id),
                "the {id} adapter owns the {name} language name alone",
            );
            assert_eq!(
                registry
                    .adapter_of_language(&name.to_ascii_uppercase())
                    .map(LanguageAdapter::id),
                Some(id),
                "the {name} language name reaches the {id} adapter through the case fold",
            );
        }
    }
}

#[test]
fn every_adapter_of_the_registry_answers_to_its_own_identifier() {
    let registry = LanguageRegistry::first_release();

    // A fence names a language, and the identifier of an adapter is the name of
    // that language. An adapter that dropped the name would leave every fence
    // of its language plain.
    for adapter in registry.adapters() {
        let id = adapter.id();
        assert!(
            adapter.language_names().contains(&id),
            "the {id} adapter answers to its own identifier",
        );
    }
}

#[test]
fn a_language_name_selects_the_adapter_of_that_language() {
    let registry = LanguageRegistry::first_release();

    assert_eq!(
        registry
            .adapter_of_language("rust")
            .map(LanguageAdapter::id),
        Some("rust")
    );
    // A declared alias reaches the same adapter as the name of the language.
    assert_eq!(
        registry.adapter_of_language("rs").map(LanguageAdapter::id),
        Some("rust")
    );
    assert_eq!(
        registry.adapter_of_language("c++").map(LanguageAdapter::id),
        Some("cpp")
    );
    // The match folds ASCII case, because the name is server text.
    assert_eq!(
        registry
            .adapter_of_language("Rust")
            .map(LanguageAdapter::id),
        Some("rust")
    );
    // Two grammars read the JSX syntax, so the two names reach two adapters.
    assert_eq!(
        registry.adapter_of_language("jsx").map(LanguageAdapter::id),
        Some("javascript")
    );
    assert_eq!(
        registry.adapter_of_language("tsx").map(LanguageAdapter::id),
        Some("tsx")
    );
}

#[test]
fn an_unknown_language_name_selects_nothing() {
    let registry = LanguageRegistry::first_release();

    // A fence may name any language of the world, so an unknown name is no
    // failure. It selects nothing, and the fence stays plain.
    assert!(registry.adapter_of_language("console").is_none());
    assert!(registry.adapter_of_language("text").is_none());
    assert!(registry.adapter_of_language("klingon").is_none());
    assert!(registry.adapter_of_language("").is_none());
    // The registry reads one complete name. A CommonMark info string may carry
    // an attribute after the name, and the reader of the fence extracts it.
    assert!(registry.adapter_of_language("rust,ignore").is_none());
    assert!(registry.adapter_of_language("rust title=\"x\"").is_none());
    // A long name selects nothing, because no declared name holds its length.
    let hostile = "rust".repeat(4096);
    assert!(registry.adapter_of_language(&hostile).is_none());
}

#[test]
fn a_language_name_selects_no_path() {
    let registry = LanguageRegistry::first_release();

    // The name key carries no path, so a file that is named after a language
    // reaches no adapter, and the two path keys keep their own answers.
    assert_eq!(
        registry.adapter(Path::new("rust")).err(),
        Some(AnalysisError::UnsupportedPath)
    );
    assert_eq!(
        registry.adapter(Path::new("python")).err(),
        Some(AnalysisError::UnsupportedPath)
    );
    assert_eq!(
        registry
            .adapter(Path::new("src/main.rs"))
            .map(LanguageAdapter::id)
            .ok(),
        Some("rust")
    );
    assert_eq!(
        registry
            .adapter(Path::new("flake.lock"))
            .map(LanguageAdapter::id)
            .ok(),
        Some("json")
    );
}

#[test]
fn a_file_name_selects_an_adapter_as_an_extension_does() {
    let registry = LanguageRegistry::first_release();

    // A lock file in the JSON format carries the extension of its tool, not
    // the extension of its format.
    assert_eq!(
        registry.adapter(Path::new("flake.lock")).unwrap().id(),
        "json"
    );
    assert_eq!(
        registry
            .adapter(Path::new("nested/flake.lock"))
            .unwrap()
            .id(),
        "json",
        "the name rule reads the file name, never the directory"
    );
    // The name is exact, so another lock file reaches no adapter.
    assert_eq!(
        registry.adapter(Path::new("Cargo.lock")).err(),
        Some(AnalysisError::UnsupportedPath)
    );
}

#[test]
fn every_registered_language_produces_terminal_independent_roles() {
    let toml = analyze_path("Cargo.toml", "# note\n[package]\nname = \"kvim\"\n");
    assert_eq!(roles(&toml, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&toml, 2).contains(&SyntaxRole::String));

    let nix = analyze_path("flake.nix", "# note\n{ value = 1; }\n");
    assert_eq!(roles(&nix, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&nix, 1).contains(&SyntaxRole::Number));

    let json = analyze_path("flake.lock", "{\n  \"nodes\": 1\n}\n");
    assert!(roles(&json, 1).contains(&SyntaxRole::String));
    assert!(roles(&json, 1).contains(&SyntaxRole::Number));

    let markdown = analyze_path("README.md", "# Title\n\ntext\n");
    assert!(roles(&markdown, 0).contains(&SyntaxRole::Type));
}

#[test]
fn each_language_reports_its_own_comment_token() {
    let registry = LanguageRegistry::first_release();

    for (path, token) in [
        ("Cargo.toml", "#"),
        ("build.sh", "#"),
        ("flake.nix", "#"),
        ("greet.fish", "#"),
        ("init.lua", "--"),
        ("main.py", "#"),
        ("main.rs", "//"),
        ("main.ts", "//"),
        ("site.scss", "//"),
    ] {
        assert_eq!(
            registry
                .adapter(Path::new(path))
                .unwrap()
                .comment()
                .line_token(),
            Some(token),
            "{path} carries its own line comment"
        );
    }
}

/// One C source that carries a comment, a nested block, and a literal.
const C_SOURCE: &str =
    "// note\nint main(void) {\n    if (1) {\n        int value = 1;\n    }\n}\n";

/// One C++ source that carries a namespace, a class, and a method.
const CPP_SOURCE: &str = "// note\nnamespace app {\nclass Shape {\n  public:\n    int area() {\n        return 1;\n    }\n};\n}\n";

/// One Zig source that carries a comment, a nested block, and a literal.
const ZIG_SOURCE: &str =
    "// note\npub fn main() void {\n    if (true) {\n        var value: u8 = 1;\n    }\n}\n";

/// One Go source that carries a comment, a switch, and one case.
const GO_SOURCE: &str =
    "// note\npackage main\n\nfunc main() {\n\tswitch 1 {\n\tcase 1:\n\t\tprintln(1)\n\t}\n}\n";

/// One assembly source that carries a comment, a label, and one instruction.
const ASM_SOURCE: &str = "# note\n_start:\n    mov $1, %rax\n";

/// One GLSL source that carries a comment, a nested block, and a literal.
const GLSL_SOURCE: &str =
    "// note\nvoid main() {\n    if (true) {\n        float value = 1.0;\n    }\n}\n";

/// One Python source that carries a comment, a nested suite, and a literal.
const PYTHON_SOURCE: &str = "# note\ndef main():\n    if True:\n        value = 1\n    return 0\n";

/// One Python source whose list spans several lines.
const PYTHON_LIST_SOURCE: &str = "values = [\n    1,\n]\n";

/// One Bash source that carries a comment, a nested block, and a literal.
const BASH_SOURCE: &str =
    "# note\nmain() {\n    if [ -n \"$1\" ]; then\n        echo 1\n    fi\n}\n";

/// One fish source that carries a comment, a nested block, and a literal.
const FISH_SOURCE: &str =
    "# note\nfunction main\n    if test -n \"$argv\"\n        echo 1\n    end\nend\n";

/// One Lua source that carries a comment, a nested block, and a table.
const LUA_SOURCE: &str = "-- note\nlocal function main()\n    if true then\n        local value = \
                          1\n    end\n    return { a = 1 }\nend\n";

#[test]
fn c_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.c", C_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
}

#[test]
fn the_c_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/main.c", C_SOURCE);
    let byte = |needle: &str| {
        C_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        C_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // A new line at the end of the signature line enters the function block.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    // A new line inside the nested block gains the second level.
    assert_eq!(
        analysis.indent_level(byte("\n        int")).unwrap().get(),
        2
    );
    // A line that starts with a closing delimiter loses one level again.
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}\n")).unwrap().get(), 0);
}

#[test]
fn cpp_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.cpp", CPP_SOURCE);

    // The comment pattern belongs to the C query, and the class name pattern
    // belongs to the C++ query, so both roles prove the joined query.
    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 5).contains(&SyntaxRole::Number));
}

#[test]
fn the_cpp_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/main.cpp", CPP_SOURCE);
    let byte = |needle: &str| {
        CPP_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // A new line at the end of the namespace line enters its declaration list.
    assert_eq!(analysis.indent_level(byte("\nclass")).unwrap().get(), 1);
    // The method body sits inside the namespace, the class, and the method.
    assert_eq!(
        analysis
            .indent_level(byte("\n        return"))
            .unwrap()
            .get(),
        3
    );
    // A line that starts with a closing delimiter loses one level again.
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 2);
    assert_eq!(analysis.indent_level(byte("};")).unwrap().get(), 1);
}

#[test]
fn zig_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.zig", ZIG_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
}

#[test]
fn the_zig_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/main.zig", ZIG_SOURCE);
    let byte = |needle: &str| {
        ZIG_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        ZIG_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // A new line at the end of the signature line enters the function block.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    // A new line inside the nested block gains the second level.
    assert_eq!(
        analysis.indent_level(byte("\n        var")).unwrap().get(),
        2
    );
    // A line that starts with a closing delimiter loses one level again.
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}\n")).unwrap().get(), 0);
}

#[test]
fn go_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("cmd/main.go", GO_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 6).contains(&SyntaxRole::Number));
}

#[test]
fn the_go_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("cmd/main.go", GO_SOURCE);
    let byte = |needle: &str| {
        GO_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        GO_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // A new line at the end of the signature line enters the function block.
    assert_eq!(analysis.indent_level(byte("\n\tswitch")).unwrap().get(), 1);
    // A case label keeps the level of its switch, because the switch itself
    // holds no indent scope.
    assert_eq!(analysis.indent_level(byte("\n\tcase")).unwrap().get(), 1);
    // The statements of one case take one more level.
    assert_eq!(
        analysis.indent_level(byte("\n\t\tprintln")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(last("}\n")).unwrap().get(), 0);
}

#[test]
fn asm_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("boot.s", ASM_SOURCE);

    // The grammar marks a comment twice, so this row also proves that a
    // decoration capture never takes the place of a role.
    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Statement));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Function));
}

#[test]
fn the_asm_indent_level_stays_flat() {
    let analysis = analyze_path("boot.s", ASM_SOURCE);
    let byte = |needle: &str| {
        ASM_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // Assembly nests through no bracketed node, so every position of the source
    // takes the same level and the user owns the layout.
    assert_eq!(analysis.indent_level(byte("\n_start")).unwrap().get(), 0);
    assert_eq!(analysis.indent_level(byte("\n    mov")).unwrap().get(), 0);
    assert_eq!(analysis.indent_level(byte("    mov")).unwrap().get(), 0);
}

#[test]
fn glsl_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("shaders/light.frag", GLSL_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
}

#[test]
fn the_glsl_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("shaders/light.frag", GLSL_SOURCE);
    let byte = |needle: &str| {
        GLSL_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        GLSL_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // A new line at the end of the signature line enters the function block.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    // A new line inside the nested block gains the second level.
    assert_eq!(
        analysis
            .indent_level(byte("\n        float"))
            .unwrap()
            .get(),
        2
    );
    // A line that starts with a closing delimiter loses one level again.
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}\n")).unwrap().get(), 0);
}

#[test]
fn python_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.py", PYTHON_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Function));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
}

/// Returns the indent-level query of one Python source.
///
/// Every Python indent case asks the same question: a new line starts at the
/// end of one line, so the query names the last text of that line and reads
/// the level of the position behind it.
fn python_level_after(source: &'static str) -> impl Fn(&str) -> u16 {
    let analysis = analyze_path("src/main.py", source);
    move |needle| {
        let end = source.find(needle).expect("the test source holds the text") + needle.len();
        analysis
            .indent_level(end)
            .expect("the position stays inside the source")
            .get()
    }
}

#[test]
fn the_python_indent_level_follows_the_compound_statements() {
    let level = python_level_after(PYTHON_SOURCE);

    // A line that opens a suite gains one level, because the compound statement
    // that owns the suite reaches the end of its own header line.
    assert_eq!(level("def main():"), 1);
    assert_eq!(level("    if True:"), 2);
    // A suite ends with indentation alone, so its scope holds the end of its
    // last line and every line of the suite keeps the same level.
    assert_eq!(level("        value = 1"), 2);
    assert_eq!(level("    return 0"), 1);
}

#[test]
fn a_python_suite_keeps_its_level_through_its_last_line() {
    let level = python_level_after("def f():\n    x = 1\n");

    // The header opens the suite, and the last statement of the suite keeps
    // that level, because no delimiter closes the suite behind it.
    assert_eq!(level("def f():"), 1);
    assert_eq!(level("    x = 1"), 1);
}

#[test]
fn a_python_header_without_a_body_still_opens_its_suite() {
    // The user has typed the header and nothing else, so the suite holds no
    // statement yet. The new line still takes the level of that suite.
    assert_eq!(python_level_after("def f():\n")("def f():"), 1);
    assert_eq!(python_level_after("if True:\n")("if True:"), 1);
}

#[test]
fn a_multi_line_python_header_indents_its_suite_once() {
    let level = python_level_after("def f(\n    a,\n):\n    x = 1\n");

    // The parameter list carries the level of its own lines, and the suite
    // starts one level in, because the header supplies that level once.
    assert_eq!(level("def f("), 1);
    assert_eq!(level("):"), 1);
    assert_eq!(level("    x = 1"), 1);
}

#[test]
fn a_python_method_takes_the_level_of_its_class() {
    let level = python_level_after("class C:\n    def m(self):\n        return 1\n");

    assert_eq!(level("    def m(self):"), 2);
    assert_eq!(level("        return 1"), 2);
}

#[test]
fn a_python_clause_keeps_the_level_of_the_statement_that_holds_it() {
    let alternative = python_level_after("if a:\n    x = 1\nelse:\n    y = 2\n");

    // `else_clause` and `except_clause` hold no scope of their own, so the
    // statement that spans them supplies the one level of their suites.
    assert_eq!(alternative("else:"), 1);
    assert_eq!(alternative("    y = 2"), 1);

    let handler = python_level_after("try:\n    x = 1\nexcept E:\n    y = 2\n");

    assert_eq!(handler("    y = 2"), 1);
}

#[test]
fn a_python_case_label_takes_one_more_level_than_its_match() {
    let level = python_level_after("match a:\n    case 1:\n        x = 1\n");

    assert_eq!(level("    case 1:"), 2);
    assert_eq!(level("        x = 1"), 2);
}

#[test]
fn a_one_line_python_suite_opens_no_block() {
    // The complete body stands on the header line, so the statement opens no
    // indented block and the next line starts at the level of the statement.
    assert_eq!(python_level_after("if a: x = 1\n")("if a: x = 1"), 0);
}

#[test]
fn a_bracketed_python_expression_indents_like_a_brace_language() {
    let level = python_level_after(PYTHON_LIST_SOURCE);

    // A bracket carries its own opening and closing character, so the list
    // behaves exactly as the equivalent node of a brace language. The list
    // therefore keeps the half-open range of the whole span.
    assert_eq!(level("values = ["), 1);
    assert_eq!(level("    1,"), 1);
    // The needle ends with the line break, so this position stands at the start
    // of the line that closes the list, and that line loses the level again.
    assert_eq!(level("    1,\n"), 0);
}

#[test]
fn bash_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("scripts/build.sh", BASH_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::String));
    // The Bash query names every command word a function and captures no
    // numeric literal, so the argument of `echo` carries the function role.
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Function));
}

#[test]
fn the_bash_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("scripts/build.sh", BASH_SOURCE);
    let byte = |needle: &str| {
        BASH_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        BASH_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every compound statement of the shell carries its own terminator, so each
    // one spans its complete body and every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("\n        echo")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("\n    fi")).unwrap().get(), 2);
    assert_eq!(analysis.indent_level(byte("\n}")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}")).unwrap().get(), 0);
}

#[test]
fn fish_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("functions/main.fish", FISH_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
}

#[test]
fn the_fish_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("functions/main.fish", FISH_SOURCE);
    let byte = |needle: &str| {
        FISH_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        FISH_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every compound statement of fish ends with the `end` keyword, so each one
    // spans its complete body and every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("\n        echo")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("\n    end")).unwrap().get(), 2);
    assert_eq!(analysis.indent_level(byte("\nend")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("end") + 3).unwrap().get(), 0);
}

#[test]
fn lua_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("plugin/init.lua", LUA_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
    // The query names a table field with the older word of the shared
    // vocabulary, so this row also proves the extended role mapping.
    assert!(roles(&analysis, 5).contains(&SyntaxRole::Property));
}

#[test]
fn the_lua_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("plugin/init.lua", LUA_SOURCE);
    let byte = |needle: &str| {
        LUA_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        LUA_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every compound statement of Lua ends with the `end` keyword, so each one
    // spans its complete body and every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    assert_eq!(
        analysis
            .indent_level(byte("\n        local"))
            .unwrap()
            .get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("\n    end")).unwrap().get(), 2);
    assert_eq!(
        analysis.indent_level(byte("\n    return")).unwrap().get(),
        1
    );
    assert_eq!(analysis.indent_level(byte("\nend")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("end") + 3).unwrap().get(), 0);
}

/// One HTML document that carries a comment, a nested element, and an attribute.
const HTML_SOURCE: &str = "<!-- note -->\n<html>\n    <body>\n        <p class=\"a\">text</p>\n    \
                           </body>\n</html>\n";

/// One CSS stylesheet that carries a comment, a nested block, and a literal.
const CSS_SOURCE: &str =
    "/* note */\ndiv .a {\n    top: 0;\n    margin: calc(\n        1px\n    );\n}\n";

/// One SCSS stylesheet that carries a comment, a nested rule, and a literal.
const SCSS_SOURCE: &str =
    "// note\n@mixin m($a) {\n    top: $a;\n    .b {\n        left: 0;\n    }\n}\n";

/// One JavaScript source that carries a comment, nested blocks, and a literal.
const JAVASCRIPT_SOURCE: &str = "// note\nfunction main(a) {\n    if (a) {\n        const o = \
                                 {\n            x: [\n                1,\n            ],\n        \
                                 };\n    }\n}\n";

/// One JavaScript source that carries the JSX dialect.
const JSX_SOURCE: &str = "const app = <div className=\"a\">text</div>;\n";

/// One TypeScript source that carries a comment, an interface, and a function.
const TYPESCRIPT_SOURCE: &str = "// note\ninterface Shape {\n    area: number;\n}\n\nfunction \
                                 main(value: Shape): number {\n    return value.area;\n}\n";

/// One TSX source that carries a comment and a nested JSX element.
const TSX_SOURCE: &str = "// note\nconst app = (\n    <div className=\"a\">\n        \
                          <span>text</span>\n    </div>\n);\n";

#[test]
fn html_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("public/index.html", HTML_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    // The markup grammars name an element with the `tag` word of the shared
    // vocabulary, so this row also proves the extended role mapping.
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Attribute));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::String));
}

#[test]
fn the_html_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("public/index.html", HTML_SOURCE);
    let byte = |needle: &str| {
        HTML_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // An element spans its start tag, its content, and its end tag, so a new
    // line inside it gains one level for each enclosing element.
    assert_eq!(
        analysis.indent_level(byte("\n    <body>")).unwrap().get(),
        1
    );
    assert_eq!(
        analysis.indent_level(byte("\n        <p")).unwrap().get(),
        2
    );
    // An end tag opens with the same character as a start tag, so no closing
    // delimiter separates the two. Both rows below therefore report one level
    // too many, which is the documented limit of the HTML indent rule.
    assert_eq!(
        analysis.indent_level(byte("\n    </body>")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("\n</html>")).unwrap().get(), 1);
}

#[test]
fn css_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("assets/site.css", CSS_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    // A tag selector names an element, so it carries the same role as an HTML
    // tag name.
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Property));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Number));
}

#[test]
fn the_css_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("assets/site.css", CSS_SOURCE);
    let byte = |needle: &str| {
        CSS_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        CSS_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every scope of CSS carries its own opening and closing character, so
    // every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    top")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("\n        1px")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("    );")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}")).unwrap().get(), 0);
}

#[test]
fn scss_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("styles/site.scss", SCSS_SOURCE);

    // The SCSS query marks a comment twice, and the second name carries no
    // role, so this row also proves that the highlighter keeps the first name.
    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    // The crate ships the SCSS patterns alone, so a property name and a literal
    // prove that the adapter joined the CSS patterns to them.
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Property));
    assert!(roles(&analysis, 4).contains(&SyntaxRole::Number));
}

#[test]
fn the_scss_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("styles/site.scss", SCSS_SOURCE);
    let byte = |needle: &str| {
        SCSS_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        SCSS_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every scope of SCSS carries its own opening and closing character, so
    // every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    top")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("\n        left")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}")).unwrap().get(), 0);
}

#[test]
fn javascript_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.js", JAVASCRIPT_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Function));
    assert!(roles(&analysis, 5).contains(&SyntaxRole::Number));
}

#[test]
fn the_javascript_adapter_reads_the_jsx_dialect() {
    // One grammar reads both dialects, so the `jsx` extension needs no adapter
    // of its own. The adapter joins the JSX patterns to the JavaScript
    // patterns, so a JSX element highlights in both files.
    for path in ["src/main.js", "src/app.jsx"] {
        let analysis = analyze_path(path, JSX_SOURCE);
        assert!(
            roles(&analysis, 0).contains(&SyntaxRole::Type),
            "{path} highlights the JSX element name"
        );
        assert!(
            roles(&analysis, 0).contains(&SyntaxRole::Attribute),
            "{path} highlights the JSX attribute name"
        );
    }
}

#[test]
fn the_javascript_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/main.js", JAVASCRIPT_SOURCE);
    let byte = |needle: &str| {
        JAVASCRIPT_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        JAVASCRIPT_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every scope of JavaScript carries its own opening and closing character,
    // so every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    if")).unwrap().get(), 1);
    assert_eq!(
        analysis
            .indent_level(byte("\n        const"))
            .unwrap()
            .get(),
        2
    );
    assert_eq!(
        analysis
            .indent_level(byte("\n                1,"))
            .unwrap()
            .get(),
        4
    );
    assert_eq!(
        analysis.indent_level(byte("            ],")).unwrap().get(),
        3
    );
    assert_eq!(analysis.indent_level(last("}")).unwrap().get(), 0);
}

#[test]
fn typescript_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/main.ts", TYPESCRIPT_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    // The crate ships the type patterns alone, so a JavaScript keyword proves
    // that the adapter joined the JavaScript patterns to them.
    assert!(roles(&analysis, 5).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 5).contains(&SyntaxRole::Function));
}

#[test]
fn the_typescript_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/main.ts", TYPESCRIPT_SOURCE);
    let byte = |needle: &str| {
        TYPESCRIPT_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // Every scope of TypeScript carries its own opening and closing character,
    // so every row below is exact.
    assert_eq!(analysis.indent_level(byte("\n    area")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("}\n\nfunction")).unwrap().get(),
        0
    );
    assert_eq!(
        analysis.indent_level(byte("\n    return")).unwrap().get(),
        1
    );
}

#[test]
fn tsx_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("src/app.tsx", TSX_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Attribute));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Type));
}

#[test]
fn the_tsx_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("src/app.tsx", TSX_SOURCE);
    let byte = |needle: &str| {
        TSX_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // A JSX element spans its opening element, its content, and its closing
    // element, so a new line inside it gains one level.
    assert_eq!(analysis.indent_level(byte("\n    <div")).unwrap().get(), 1);
    assert_eq!(
        analysis
            .indent_level(byte("\n        <span"))
            .unwrap()
            .get(),
        2
    );
    // A closing element opens with the same character as an opening element, so
    // the row below reports one level too many. That is the documented limit of
    // the TSX indent rule.
    assert_eq!(
        analysis.indent_level(byte("\n    </div>")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte(");")).unwrap().get(), 0);
}

/// One YAML document that carries a comment, nested blocks, and a literal.
const YAML_SOURCE: &str = "# note\nroot:\n  a: 1\n  b: true\nlist:\n  - one\n  - name: x\n    \
                           id: 2\n";

/// One XML document that carries a comment, an attribute, and a nested element.
const XML_SOURCE: &str = "<!-- note -->\n<root attr=\"v\">\n    <child>text</child>\n</root>\n";

/// One Terraform configuration that carries a comment, a block, and an object.
const TERRAFORM_SOURCE: &str = "# note\nresource \"aws_s3_bucket\" \"b\" {\n    bucket = \
                                \"name\"\n    tags = {\n        env = \"dev\"\n    }\n}\n";

/// One SQL file that carries a comment, a column list, and a nested query.
const SQL_SOURCE: &str = "-- note\ncreate table users (\n    id int primary key,\n    name \
                          varchar(10)\n);\n\nselect id\nfrom users\nwhere id in (\n    select \
                          id\n    from admins\n);\n";

#[test]
fn yaml_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("deploy/values.yaml", YAML_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Property));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Number));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Boolean));
}

/// Returns the indent-level query of one YAML source.
///
/// Every YAML indent case asks the same question that the Python cases ask: a
/// new line starts at the end of one line, so the query names the last text of
/// that line and reads the level of the position behind it.
fn yaml_level_after(source: &'static str) -> impl Fn(&str) -> u16 {
    let analysis = analyze_path("deploy/values.yaml", source);
    move |needle| {
        let end = source.find(needle).expect("the test source holds the text") + needle.len();
        analysis
            .indent_level(end)
            .expect("the position stays inside the source")
            .get()
    }
}

#[test]
fn the_yaml_indent_level_follows_the_block_entries() {
    let level = yaml_level_after(YAML_SOURCE);

    // An entry that owns a nested block supplies the level of that block, and
    // the block closes with indentation alone, so the entry holds every line of
    // the block through the last one.
    assert_eq!(level("root:"), 1);
    assert_eq!(level("  a: 1"), 1);
    assert_eq!(level("  b: true"), 1);
    assert_eq!(level("list:"), 1);
    assert_eq!(level("  - one"), 1);
    assert_eq!(level("  - name: x"), 2);
    assert_eq!(level("    id: 2"), 2);
}

#[test]
fn a_yaml_block_mapping_keeps_its_level_through_its_last_line() {
    let level = yaml_level_after("a:\n  b: 1\n  c: 2\nd: 3\n");

    // The entry opens the mapping, and every line of the mapping keeps that
    // level, because no delimiter closes the mapping behind its last entry.
    assert_eq!(level("a:"), 1);
    assert_eq!(level("  b: 1"), 1);
    assert_eq!(level("  c: 2"), 1);
    // The next entry stands outside the mapping, so it takes no level from it.
    assert_eq!(level("d: 3"), 0);
}

#[test]
fn a_yaml_entry_with_a_scalar_value_opens_no_block() {
    let level = yaml_level_after("a: 1\nb: 2\n");

    // The complete value stands on the entry line, so the entry opens no block.
    assert_eq!(level("a: 1"), 0);
}

#[test]
fn a_yaml_block_sequence_keeps_its_level_through_its_last_item() {
    let level = yaml_level_after("a:\n  - x\n  - y\nb: 1\n");

    // The entry that owns the sequence supplies the level of every item, so an
    // item needs no scope of its own.
    assert_eq!(level("  - x"), 1);
    assert_eq!(level("  - y"), 1);
    assert_eq!(level("b: 1"), 0);
}

#[test]
fn a_nested_yaml_mapping_takes_one_level_for_each_entry() {
    let level = yaml_level_after("a:\n  b:\n    c: 1\n");

    assert_eq!(level("  b:"), 2);
    assert_eq!(level("    c: 1"), 2);
}

#[test]
fn a_yaml_block_scalar_takes_the_level_of_its_entry() {
    let level = yaml_level_after("a: |\n  one\n  two\nb: 2\n");

    // The value node starts on the entry line, but the scalar content follows
    // on a later row and carries no scope of its own, so the entry is the one
    // source of its level.
    assert_eq!(level("a: |"), 1);
    assert_eq!(level("  one"), 1);
    assert_eq!(level("  two"), 1);
    assert_eq!(level("b: 2"), 0);
}

#[test]
fn a_multi_line_yaml_flow_value_takes_one_level_only() {
    let level = yaml_level_after("a: [\n  1,\n]\n");

    // The flow sequence carries its own brackets and supplies its own level, so
    // the entry that holds it adds no second one.
    assert_eq!(level("a: ["), 1);
    assert_eq!(level("  1,"), 1);
}

#[test]
fn a_yaml_sequence_of_mappings_indents_each_entry_once() {
    let under_key = yaml_level_after("steps:\n  - name: a\n    run: b\n");

    // The entry supplies the level of the sequence, and the item supplies the
    // level of the mapping that it holds.
    assert_eq!(under_key("steps:"), 1);
    assert_eq!(under_key("  - name: a"), 2);
    assert_eq!(under_key("    run: b"), 2);

    let top_level = yaml_level_after("- a: 1\n  b: 2\n");

    // A top-level item holds a mapping, so its own whole span supplies the one
    // level that the mapping needs.
    assert_eq!(top_level("- a: 1"), 1);
    assert_eq!(top_level("  b: 2"), 1);

    let scalars = yaml_level_after("- a\n- b\n");

    assert_eq!(scalars("- a"), 0);
}

#[test]
fn xml_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("build/pom.xml", XML_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    // A tag names the kind of an element, so it carries the type role that
    // every markup grammar of the registry shares.
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Property));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::String));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Type));
}

#[test]
fn the_xml_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("build/pom.xml", XML_SOURCE);
    let byte = |needle: &str| {
        XML_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };

    // An element spans its start tag, its content, and its end tag, so a new
    // line inside it gains one level.
    assert_eq!(
        analysis.indent_level(byte("\n    <child>")).unwrap().get(),
        1
    );
    // An end tag opens with the same character as a start tag, so the row below
    // reports one level too many. That is the documented limit of the XML
    // indent rule.
    assert_eq!(analysis.indent_level(byte("\n</root>")).unwrap().get(), 1);
}

#[test]
fn terraform_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("infra/main.tf", TERRAFORM_SOURCE);

    // The grammar crate ships no query, so every row below also proves that the
    // vendored query compiled against this grammar and matched its nodes.
    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 1).contains(&SyntaxRole::String));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Property));
    assert!(roles(&analysis, 4).contains(&SyntaxRole::Property));
}

#[test]
fn the_terraform_indent_level_follows_the_syntax_tree() {
    let analysis = analyze_path("infra/main.tf", TERRAFORM_SOURCE);
    let byte = |needle: &str| {
        TERRAFORM_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        TERRAFORM_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every scope of Terraform carries its own opening and closing character,
    // so every row below is exact.
    assert_eq!(
        analysis.indent_level(byte("\n    bucket")).unwrap().get(),
        1
    );
    assert_eq!(
        analysis.indent_level(byte("\n        env")).unwrap().get(),
        2
    );
    assert_eq!(analysis.indent_level(byte("    }")).unwrap().get(), 1);
    assert_eq!(analysis.indent_level(last("}")).unwrap().get(), 0);
}

#[test]
fn sql_source_produces_terminal_independent_roles() {
    let analysis = analyze_path("migrations/001_users.sql", SQL_SOURCE);

    assert_eq!(roles(&analysis, 0), vec![SyntaxRole::Comment]);
    assert!(roles(&analysis, 1).contains(&SyntaxRole::Keyword));
    assert!(roles(&analysis, 2).contains(&SyntaxRole::Type));
    assert!(roles(&analysis, 3).contains(&SyntaxRole::Number));
    // A selected column is a field of its relation, so it takes the property
    // role of the shared vocabulary.
    assert!(roles(&analysis, 6).contains(&SyntaxRole::Property));
}

#[test]
fn the_sql_indent_level_follows_the_parenthesized_scopes() {
    let analysis = analyze_path("migrations/001_users.sql", SQL_SOURCE);
    let byte = |needle: &str| {
        SQL_SOURCE
            .find(needle)
            .expect("the test source holds the text")
    };
    let last = |needle: &str| {
        SQL_SOURCE
            .rfind(needle)
            .expect("the test source holds the text")
    };

    // Every scope of SQL carries its own opening and closing character, so
    // every row below is exact.
    assert_eq!(
        analysis.indent_level(byte("\n    id int")).unwrap().get(),
        1
    );
    assert_eq!(analysis.indent_level(byte("\n    name")).unwrap().get(), 1);
    assert_eq!(
        analysis.indent_level(byte("\n    select")).unwrap().get(),
        1
    );
    assert_eq!(
        analysis
            .indent_level(byte("\n    from admins"))
            .unwrap()
            .get(),
        1
    );
    assert_eq!(analysis.indent_level(last(")")).unwrap().get(), 0);
    // A select list carries no delimiter, so it takes no level of its own and
    // the user indents its continuation.
    assert_eq!(
        analysis.indent_level(byte("\nfrom users")).unwrap().get(),
        0
    );
}

/// One Nix module that carries a `let ... in`, a list, and a nested attribute
/// set.
///
/// The shape repeats a reported home-manager module, which is the smallest
/// source that reproduces the `let` body defect.
const NIX_LET_SOURCE: &str = concat!(
    "{ config, pkgs, ... }:\n",
    "\n",
    "let\n",
    "  guard = 1;\n",
    "in\n",
    "{\n",
    "  home.packages = [\n",
    "    pkgs.opencode\n",
    "  ];\n",
    "\n",
    "  xdg.configFile.\"keel\" = {\n",
    "    source = ./files/opencode;\n",
    "    recursive = true;\n",
    "  };\n",
    "}\n",
);

#[test]
fn the_nix_let_body_takes_no_level_from_the_let() {
    let analysis = analyze_path("home.nix", NIX_LET_SOURCE);
    // A new line starts at the end of one line, so every row below queries the
    // last byte of the named text.
    let end_of = |line: &str| {
        NIX_LET_SOURCE
            .find(line)
            .expect("the test source holds the line")
            + line.len()
    };

    // A Nix `let_expression` spans the attribute set after its `in` keyword,
    // and that attribute set carries its own level. The `let` therefore indents
    // its bindings only, and every row of the body counts one level less than
    // the whole node would give it.
    assert_eq!(
        analysis.indent_level(end_of("  guard = 1;")).unwrap().get(),
        1
    );
    assert_eq!(
        analysis
            .indent_level(end_of("  home.packages = ["))
            .unwrap()
            .get(),
        2
    );
    assert_eq!(
        analysis
            .indent_level(end_of("    pkgs.opencode"))
            .unwrap()
            .get(),
        2
    );
    assert_eq!(analysis.indent_level(end_of("  ];")).unwrap().get(), 1);
    assert_eq!(
        analysis
            .indent_level(end_of("    recursive = true;"))
            .unwrap()
            .get(),
        2
    );
    // The reported case. A new line after the last `};` of the file takes one
    // level, not two.
    assert_eq!(analysis.indent_level(end_of("  };")).unwrap().get(), 1);
}

#[test]
fn a_language_without_a_comment_keeps_the_toggle_disabled() {
    let registry = LanguageRegistry::first_release();

    // JSON and Markdown define no comment, so the toggle finds no token and
    // reports the same reason that a file without an adapter reports.
    for path in ["flake.lock", "package.json", "README.md"] {
        let comment = registry.adapter(Path::new(path)).unwrap().comment();
        assert_eq!(comment.line_token(), None, "{path} has no line comment");
        assert_eq!(comment.block(), None, "{path} has no block comment");
    }
}

/// A deterministic formatter for the process tests.
///
/// `tr` is a POSIX command, and it maps every lowercase letter onto its
/// uppercase letter. The tests therefore prove that the buffer reaches the
/// standard input of the program and that the formatted document returns on the
/// standard output, without a formatter of the host system.
const UPPERCASE_FORMATTER: FormatterDeclaration = FormatterDeclaration {
    program: "tr",
    args: &[
        FormatterArgument::Literal("a-z"),
        FormatterArgument::Literal("A-Z"),
    ],
};

/// A program that no host holds, which proves the missing-formatter state.
const MISSING_FORMATTER: FormatterDeclaration = FormatterDeclaration {
    program: "kvim-formatter-that-no-host-holds",
    args: &[],
};

/// Returns one captured process result.
fn process_output(status_code: Option<i32>, stdout: &[u8]) -> ProcessOutput {
    ProcessOutput {
        status_code,
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
        truncated: false,
    }
}

/// Returns one run of the Nix formatter over the given buffer text.
fn nix_run(content: &str) -> (TextBuffer, FormatterRequest) {
    let text = buffer(content);
    let declaration = NixAdapter::new()
        .external_formatter()
        .expect("the Nix adapter declares a formatter");
    let request = FormatterRequest::new(
        declaration,
        PathBuf::from("/workspace/flake.nix"),
        text.version(),
        text.to_string(),
    );
    (text, request)
}

/// Runs one formatter through the bounded process service, exactly as the
/// terminal event loop does.
///
/// The call runs a real program, so it proves the arguments and the standard
/// input of [`FormatterRequest::command`]. A recorded output can never prove
/// them.
async fn run_formatter(
    request: FormatterRequest,
) -> Result<Option<FormattedDocument>, FormatterFailure> {
    let limits = RuntimeLimits::new(1, 1).expect("every capacity is nonzero");
    let (runtime, mut events) = Runtime::<ProcessOutput>::with_limits(limits);
    let handle =
        PublicationGate::default().begin(RequestSlot::new(1), &runtime.cancellation_root());
    runtime
        .submit_process(handle, request.command(), |output| output)
        .expect("the isolated runtime holds one free permit");
    let event = events
        .recv()
        .await
        .expect("every accepted request produces one result");
    runtime.shutdown().await;
    match event.result {
        Ok(output) => request.publish(&output),
        Err(error) => Err(FormatterFailure::of(&error)),
    }
}

#[test]
fn an_external_formatter_takes_precedence_over_a_formatting_server() {
    // The Nix adapter declares both, so the precedence rule decides.
    let nix = NixAdapter::new();
    assert_eq!(
        nix.language_servers()[0].formatting,
        ServerFormatting::Enabled,
        "the declared server keeps the fallback role"
    );
    assert!(
        matches!(
            nix.formatter(),
            Some(LanguageFormatter::External(declaration)) if declaration.program == "nixfmt"
        ),
        "the declared program formats a Nix buffer"
    );

    // Rust declares no program, so its server formats the buffer.
    assert!(
        matches!(
            RustAdapter::new().formatter(),
            Some(LanguageFormatter::Server(declaration)) if declaration.id == "rust_analyzer"
        ),
        "a language without a program keeps its server formatter"
    );

    // An adapter that declares neither has no formatter at all.
    assert!(SecondAdapter.formatter().is_none());
}

#[test]
fn every_registered_adapter_declares_the_formatter_of_its_language() {
    let registry = LanguageRegistry::first_release();

    for (path, program, formats) in [
        ("boot.s", None, false),
        ("Cargo.toml", Some("taplo"), true),
        ("cmd/main.go", Some("goimports"), true),
        ("flake.nix", Some("nixfmt"), true),
        ("include/api.h", Some("clang-format"), true),
        ("package.json", Some("prettier"), true),
        ("README.md", Some("prettier"), true),
        ("shaders/light.frag", None, true),
        ("src/main.cpp", Some("clang-format"), true),
        ("src/main.rs", None, true),
        ("src/main.zig", None, true),
    ] {
        let adapter = registry
            .adapter(Path::new(path))
            .expect("the path belongs to one adapter");
        let declaration = adapter.external_formatter();
        assert_eq!(
            declaration.map(|declaration| declaration.program),
            program,
            "{path} declares its own external formatter",
        );
        assert!(
            declaration.is_none_or(declaration_is_valid),
            "{path} names a program and at most {FORMATTER_ARGS_MAX} arguments",
        );
        assert_eq!(
            adapter.formatter().is_some(),
            formats,
            "{path} formats through one of the two paths, or through neither",
        );
    }
}

#[test]
fn the_json_formatter_names_its_parser_for_a_path_whose_extension_does_not() {
    // `prettier` selects its parser from the extension of the document path.
    // The JSON adapter also owns a lock file whose extension names no format,
    // so the command must name the parser itself. A command without that name
    // reaches `prettier`, and `prettier` then refuses the document.
    let text = buffer("{\"a\":1}\n");
    let declaration = JsonAdapter::new()
        .external_formatter()
        .expect("the JSON adapter declares a formatter");

    let request = FormatterRequest::new(
        declaration,
        PathBuf::from("/workspace/flake.lock"),
        text.version(),
        text.to_string(),
    );
    let command = request.command();

    assert_eq!(command.program, "prettier");
    assert_eq!(
        command.args,
        vec![
            OsString::from("--parser"),
            OsString::from("json"),
            OsString::from("--stdin-filepath"),
            OsString::from("/workspace/flake.lock"),
        ],
        "the command names the parser, and it keeps the path that finds the configuration"
    );
}

#[test]
fn the_formatter_command_substitutes_the_document_path() {
    let text = buffer("#  Title\n");
    let declaration = MarkdownAdapter::new()
        .external_formatter()
        .expect("the Markdown adapter declares a formatter");

    let request = FormatterRequest::new(
        declaration,
        PathBuf::from("/workspace/notes.md"),
        text.version(),
        text.to_string(),
    );
    let command = request.command();

    assert_eq!(command.program, "prettier");
    assert_eq!(
        command.args,
        vec![
            OsString::from("--stdin-filepath"),
            OsString::from("/workspace/notes.md"),
        ],
        "prettier selects its parser from the document path"
    );
    assert_eq!(command.stdin, b"#  Title\n", "the buffer reaches stdin");
    assert_eq!(
        command.current_dir, None,
        "a caller that names no directory keeps that of the process"
    );
    let placed = request.in_directory(PathBuf::from("/workspace"));
    assert_eq!(
        placed.command().current_dir.as_deref(),
        Some(Path::new("/workspace"))
    );
    assert_eq!(
        command.stdout_bound,
        OutputBound::Bytes(FORMATTER_OUTPUT_BYTES_MAX)
    );
    assert_eq!(command.deadline, None);
}

#[test]
fn a_formatter_answer_that_kvim_cannot_use_changes_nothing() {
    let (_text, request) = nix_run("{  }\n");

    assert_eq!(
        request.publish(&process_output(Some(1), b"{ }\n")),
        Err(FormatterFailure::Failed(FormatterFault::ExitCode(Some(1)))),
        "a non-zero exit code reports a refusal"
    );
    assert_eq!(
        request.publish(&process_output(Some(0), &[0xff, 0xfe])),
        Err(FormatterFailure::Failed(FormatterFault::NotUtf8)),
        "bytes that are not UTF-8 name no document"
    );
    assert_eq!(
        request.publish(&process_output(Some(0), b"")),
        Err(FormatterFailure::Failed(FormatterFault::EmptyOutput)),
        "a program that writes nothing formatted nothing"
    );
    assert_eq!(
        request.publish(&process_output(Some(0), b"{  }\n")),
        Ok(None),
        "a buffer that already matches its formatter records no undo step"
    );
}

#[test]
fn a_formatted_document_replaces_the_buffer_as_one_transaction() {
    let (mut text, request) = nix_run("{  }\n");
    let document = request
        .publish(&process_output(Some(0), b"{ }\n"))
        .expect("the program reported success")
        .expect("the program changed the document");
    let cursor = text.char_position(0).expect("the position exists");

    let transaction = document
        .transaction(&text, cursor)
        .expect("the buffer still holds the version of the request");

    assert_eq!(
        transaction.changes().len(),
        1,
        "one undo reverses a complete format"
    );
    text.apply(transaction).expect("the range fits the buffer");
    assert_eq!(text.to_string(), "{ }\n");
}

#[test]
fn a_formatted_document_of_an_obsolete_buffer_version_is_rejected() {
    let (mut text, request) = nix_run("{  }\n");
    let document = request
        .publish(&process_output(Some(0), b"{ }\n"))
        .expect("the program reported success")
        .expect("the program changed the document");

    // The user types while the formatter runs, so the answer describes text
    // that the buffer no longer holds.
    let at = text.char_position(0).expect("the position exists");
    text.apply(EditTransaction::single(at, TextChange::insert(at, "#")))
        .expect("the position fits");
    let cursor = text.char_position(0).expect("the position exists");

    assert_eq!(
        document.transaction(&text, cursor),
        Err(FormatterFailure::Obsolete)
    );
    assert_eq!(
        text.to_string(),
        "#{  }\n",
        "the buffer keeps what the user typed"
    );
}

#[test]
fn a_formatted_document_of_an_obsolete_buffer_generation_is_rejected() {
    let (mut text, request) = nix_run("{  }\n");
    let document = request
        .publish(&process_output(Some(0), b"{ }\n"))
        .expect("the program reported success")
        .expect("the program changed the document");
    let replacement = TextBuffer::from_text("{  }\n", text.bytes_max())
        .expect("the replacement fits the persistent limit");
    text.advance_replacement(replacement);
    let cursor = text.char_position(0).expect("the position exists");

    assert_eq!(text.version().get(), 0);
    assert_eq!(
        document.transaction(&text, cursor),
        Err(FormatterFailure::Obsolete),
        "equal edit versions in different generations are not interchangeable"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bounded_process_service_formats_one_buffer_off_the_event_loop() {
    let text = buffer("let value = 1;\n");
    let request = FormatterRequest::new(
        &UPPERCASE_FORMATTER,
        PathBuf::from("/workspace/main.kv"),
        text.revision(),
        text.to_string(),
    );

    let document = run_formatter(request)
        .await
        .expect("the program ran and reported success")
        .expect("the program changed the document");

    assert_eq!(document.text(), "LET VALUE = 1;\n");
    assert_eq!(document.revision(), text.revision());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_formatter_that_the_host_does_not_hold_reports_that_it_is_not_installed() {
    let text = buffer("let value = 1;\n");
    let request = FormatterRequest::new(
        &MISSING_FORMATTER,
        PathBuf::from("/workspace/main.kv"),
        text.version(),
        text.to_string(),
    );

    assert_eq!(
        run_formatter(request).await,
        Err(FormatterFailure::NotInstalled)
    );
}

#[test]
fn a_formatter_answer_ends_its_lines_as_a_crlf_buffer_does() {
    let cases = [
        // A buffer with CRLF lines only takes the answer with CRLF.
        ("{  }\r\n", "{ }\n", "{ }\r\n"),
        // A buffer with mixed endings takes the answer as the program wrote it.
        ("{\r\n  }\n", "{\r\n }\n", "{\r\n }\n"),
        // The text of a buffer ends with a line ending.
        ("{  }\n", "{ }", "{ }\n"),
    ];
    for (content, answer, expected) in cases {
        let (mut text, request) = nix_run(content);
        let document = request
            .publish(&process_output(Some(0), answer.as_bytes()))
            .expect("the program reported success")
            .expect("the program changed the document");
        let cursor = text.char_position(0).expect("the position exists");
        let transaction = document
            .transaction(&text, cursor)
            .expect("the buffer still holds the version of the request");
        text.apply(transaction).expect("the range fits the buffer");
        assert_eq!(text.to_string(), expected, "{answer:?} for {content:?}");
    }
}

// The language server protocol ends a line at LF, CRLF, and a lone CR. The
// buffer ends a line at LF and CRLF only.
#[test]
fn a_protocol_position_counts_a_lone_carriage_return_as_a_line_end() {
    let text = buffer("a\u{c}b\u{2028}c\rde\r\nfg\r\r\nh\n");
    // The buffer character, then the protocol line and byte column.
    let cases = [
        (0, 0, 0),
        (4, 0, 6),
        (6, 1, 0),
        (8, 1, 2),
        (10, 2, 0),
        (12, 2, 2),
        (13, 3, 0),
        (15, 4, 0),
    ];
    for (character, line, column) in cases {
        let position = text.char_position(character).expect("the position exists");
        let protocol = DocumentPosition::new(line, column);
        assert_eq!(document_position(&text, position), protocol, "{character}");
        assert_eq!(
            buffer_position(protocol, &text).expect("the buffer holds the position"),
            position,
            "{protocol:?}"
        );
    }
    assert_eq!(
        buffer_span(
            SourceSpan::new(DocumentPosition::new(1, 0), DocumentPosition::new(2, 1)),
            &text
        ),
        SourceSpan::new(DocumentPosition::new(0, 8), DocumentPosition::new(1, 1)),
    );
}

// The end of the text is the empty protocol line behind the last buffer line,
// so no position of a buffer is lost on the way to a server and back.
#[test]
fn every_buffer_position_returns_from_the_protocol_unchanged() {
    for content in [
        "",
        "a\nbc\n",
        "a\r\nbc\r\n",
        "a\rbc\rd\n",
        "a\r\nb\nc\rd\r\r\n\u{e9}\n",
    ] {
        let text = buffer(content);
        for character in 0..=text.len_chars() {
            let position = text.char_position(character).expect("the position exists");
            let protocol = document_position(&text, position);
            assert_eq!(
                buffer_position(protocol, &text).ok(),
                Some(position),
                "{character} of {content:?}"
            );
        }
    }
}

#[test]
fn a_format_of_the_whole_document_keeps_the_final_line_ending() {
    // The buffer, the start of the edited span, the new text, and the result.
    // Each span reaches the end of the text.
    let cases = [
        ("a\nb\n", (0, 0), "A\nB\n", "A\nB\n"),
        ("a\nb\n", (0, 0), "A\nB", "A\nB\n"),
        ("a\r\nb\r\n", (0, 0), "A\nB", "A\r\nB\r\n"),
        ("a\rb\n", (0, 0), "A\rB", "A\rB\n"),
        ("a\nb\n", (0, 0), "", "\n"),
        // The server removes the last line ending only, or the last line.
        ("a\nb\n", (1, 1), "", "a\nb\n"),
        ("a\nb\n", (1, 0), "", "a\n"),
    ];
    for (content, start, new_text, expected) in cases {
        let mut text = buffer(content);
        let span = SourceSpan::new(
            DocumentPosition::new(start.0, start.1),
            DocumentPosition::new(2, 0),
        );
        let edits = FormatEdits::new(
            PathBuf::from("/workspace/main.rs"),
            text.revision(),
            vec![TextEdit {
                span,
                text: new_text.to_owned(),
            }],
        );
        let cursor = text.char_position(0).expect("the position exists");
        let transaction = edits
            .transaction(&text, cursor)
            .expect("the buffer holds the range")
            .expect("the edit changes the text");
        text.apply(transaction).expect("the text keeps its ending");
        assert_eq!(text.to_string(), expected, "{new_text:?} for {content:?}");
    }
}

// A formatter or a language server counts lines as the buffer does, and its
// new text takes the line ending of the buffer.
#[test]
fn a_formatting_edit_changes_the_line_that_it_names() {
    let mut text = buffer("a\u{c}\u{2028}\r\nb\r\nc\r\n");
    let span = SourceSpan::new(DocumentPosition::new(2, 0), DocumentPosition::new(2, 1));
    let edits = FormatEdits::new(
        PathBuf::from("/workspace/main.rs"),
        text.revision(),
        vec![TextEdit {
            span,
            text: "C\nd".to_owned(),
        }],
    );
    let cursor = text.char_position(0).expect("the position exists");
    let transaction = edits
        .transaction(&text, cursor)
        .expect("the buffer holds the range")
        .expect("the edit changes the text");
    text.apply(transaction).expect("the range fits the buffer");
    assert_eq!(text.to_string(), "a\u{c}\u{2028}\r\nb\r\nC\r\nd\r\n");
}

// The text ends with a line ending, so the protocol holds one empty line behind
// the last line. A column behind the end of a line stops at the end of that
// line, in front of its line ending.
#[test]
fn a_formatting_edit_behind_an_end_stops_at_that_end() {
    // The buffer, the edited span, the new text, and the result.
    let cases = [
        ("fn main() {}\n\n\n", (1, 0), (3, 0), "", "fn main() {}\n"),
        ("ab  \r\n", (0, 2), (0, 999), "", "ab\r\n"),
        ("ab  \n", (0, 2), (0, 999), "", "ab\n"),
    ];
    for (content, start, end, new_text, expected) in cases {
        let mut text = buffer(content);
        let edits = FormatEdits::new(
            PathBuf::from("/workspace/main.rs"),
            text.revision(),
            vec![TextEdit {
                span: SourceSpan::new(
                    DocumentPosition::new(start.0, start.1),
                    DocumentPosition::new(end.0, end.1),
                ),
                text: new_text.to_owned(),
            }],
        );
        let cursor = text.char_position(0).expect("the position exists");
        let transaction = edits
            .transaction(&text, cursor)
            .expect("the buffer holds the range")
            .expect("the edit changes the text");
        text.apply(transaction).expect("the range fits the buffer");
        assert_eq!(text.to_string(), expected, "{content:?}");
    }
}

#[test]
fn one_deep_syntax_error_keeps_the_highlights() {
    let nesting = ANALYSIS_DEPTH_MAX + 12;
    let source = format!("{}1 2{}\n", "[".repeat(nesting), "]".repeat(nesting));

    let analysis = analyze_path("/workspace/deep.json", &source);

    assert!(!analysis.highlights().is_empty());
}
