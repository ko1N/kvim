# Architecture

## Purpose

The goal of kvim is to replicate Neovim and the user's Neovim configuration
closely in one Rust program (D-007). Every choice below serves that goal.

This document owns the workspace shape, the crate boundaries, the dependency
direction, state ownership, and the dependency ledger for kvim.

kvim is an embeddable editor platform and a standalone terminal modal editor.
The `kvim` executable consumes the same public library APIs as an external host.
macOS and Linux use one editor model. Platform branches stay in terminal,
process, filesystem, clipboard, and packaging boundaries.

## Workspace

The repository uses one Cargo workspace. Every charter below is one library
crate under `crates/`, plus the `kvim` binary crate that produces the
executable.

One crate for each charter makes the dependency direction a compile error
instead of a review rule. A reverse dependency no longer builds, so the layering
below cannot drift.

Build time is the second reason. One 41,000-line crate is the smallest unit that
`cargo` can recompile, so an edit anywhere recompiled all of it. After the
split, an edit recompiles its own crate and the crates above it only. The
measured gain on a warm incremental cache is small. This codebase already
compiles in seconds. A one-item edit cost about 0.7 s to check and about 1.3 s
to build before the split. The enforced boundary, not the clock, is the reason
to keep the split.

Keep the crate set below stable. Add a crate only when a new charter appears.

### Source Files

A production source file holds about 1,000 lines (D-044). A file slightly above
that number is fine while it stays one cohesive unit that makes sense from a code
point of view. A repository test fails above 1,200 lines. The files above that
number sit in a baseline file, and each count may only shrink. Unit test files,
the `tests/` directories, and the `examples/` directories are outside the rule.

## Crates

| Crate | Charter |
|---|---|
| `kvim-core` | Deterministic text model: rope buffer, validated coordinates, edit transactions, undo and redo. Performs no input or output. |
| `kvim-editor` | Modal editing state: cursors, selections, text objects, motions, operators, registers, search, dot-repeat, and the viewport of each window. |
| `kvim-keymap` | Terminal-neutral keys and pointer values, generic bindings, the shared resolver with its one pending sequence, published input contexts, dispatch ownership, and which-key hints. |
| `kvim-path` | Canonical worktree roots, safe relative paths, and descriptor-relative capability access. |
| `kvim-fuzzy` | The deterministic fuzzy score of one candidate against one query, and the one rule that ranks a candidate list from those scores. Names no path, no buffer, and no editor concept. Depends on no other crate. |
| `kvim-syntax` | Grammar selection, parser ownership, bounded highlighting, and stable theme-independent syntax classes. |
| `kvim-lsp` | Language-neutral project sessions, validated process launch requests, injectable launch and lifecycle capabilities, protocol state, diagnostics, deadlines, cancellation, restart, and shutdown. |
| `kvim-ui` | Generic ratatui split with its adaptive orientation rule, the one scroll and motion rule of every bounded list, the tree sidebar with its indent guide rule, the domain-neutral selector over `kvim-fuzzy`, the bounded one-line input painter, bounded action-agnostic dialogs with deterministic layout, rendering, choice placements, and pointer hit-testing, which-key presentation, and the host-workspace composer over `kvim-keymap`. |
| `kvim-input` | Kvim commands, modes, prompts, the semantic reducer for counts, operators, registers, and text objects, and the standalone binding preset. Builds on `kvim-keymap`. |
| `kvim-language` | Grammar-independent language service profiles and headless diagnostics composition, plus optional syntax and editor adapters, indentation, formatting, hover markup, and editor publication gates. The first-release service registry holds 25 profiles. [`language-services.md`](language-services.md) owns the table. |
| `kvim-clipboard` | The system clipboard boundary. Runs the platform clipboard command through the bounded process service. Holds no register value. |
| `kvim-runtime` | Bounded background work: process and worker services, the filesystem watch service, cancellation, deadlines, request identity, and publication gates. |
| `kvim-settings` | The `EditorSettings` structure and its defaults. Depends on no other crate. |
| `kvim-terminal` | Terminal lifecycle and conversion from crossterm events into terminal-neutral keys and pointer values owned by `kvim-keymap`. |
| `kvim-tui` | Internal presentation implementation. It owns no terminal and no event loop. Its hidden adapter seam is not a supported host contract. |
| `kvim-workspace` | Files, the bounded buffer collection and its aggregate modification predicate, recovery records for dirty file-backed buffers, tree state, Git status reads, workspace mutations, and pickers built on the domain-neutral selector of `kvim-ui`. It owns no host worktree list or focus policy. |
| `kvim-embed` | The only supported high-level editor facade. It publishes the rendered `MemoryEditor`, optional `WorktreeEditor`, host-resolved binding composition, independent presentation, the source-change report of a host, and semantic command/status/sidebar state. It owns facade lifecycle, outcomes, and bounded execution capacity. |
| `kvim` | Raw mode, the alternate screen, standard input and output, terminal events, signals, panic restoration, cursor application, runtime startup, redraw scheduling, shutdown order, and the standalone application loop. |

Crates communicate through narrow contracts. Generic terminal, runtime, window,
and file code must not contain language-specific path rules. Only a language
adapter selects a path, by file extension or by file name. A lock file that
carries the format of another language, for example `flake.lock`, reaches its
adapter through the file-name key.

One narrow exception exists. The file tree selects an icon by file extension and
by well-known file name. The which-key overlay selects an icon by command group.
An icon is presentation data, so one table serves both and lives in `kvim-tui`
beside the theme. An icon must never select a parser, an indent rule, a comment
token, or a language server. No icon value may reach the language adapters.
[`files.md`](files.md) owns the icon table.

The color palette follows the same rule. A color is presentation data, so the
complete palette lives in `crates/kvim-tui/src/theme.rs` beside the semantic
roles, and `EditorSettings` holds no color. This keeps recoloring the editor to
one file and one rebuild. A test fails when a color reaches any other module of
the crate. [`windows.md`](windows.md) owns the palette.

`kvim-language` and `kvim-workspace` each publish one test seam behind a
`test-support` feature: the mock language server and the temporary-directory
helper. The editor tests of `kvim-tui` drive both, so one mock server and one
directory helper serve every layer. A normal build enables neither feature.

## Tests And The Ambient Environment

A test states every path and every value that it needs. It never passes or
fails by a property of the host that runs it. Three rules hold:

-  The temporary-directory helper returns a canonical path. A host can reach its
  temporary directory through a symbolic link, as macOS does with `/tmp`. Such a
  link must not make two spellings of one path look different. A test that needs
  two spellings of one file builds the second spelling itself, for example with
  a parent step. So the two paths differ on every host.
- A test asserts a message that holds a path against the message of the
  session, never against the painted message line. The message line paints one
  terminal row and drops every character behind it, so the length of the
  ambient temporary directory would decide the result.
- A test that needs the editor state directory receives the directory as a
  value. It never reads `HOME` or `XDG_STATE_HOME`, and it never returns early
  when the host reports no state directory.

The product follows the same rule. The `kvim` binary is the only reader of
`HOME` and `XDG_STATE_HOME`. It passes the state directory and the home
directory to the editor as values. So no library and no test writes into the
real home by default. `crates/kvim/tests/repository_policy.rs` fails when
another crate names one of these variables. A `$NAME` in a typed path follows
the same rule. The binary passes the lookup of the variables, and a test passes
its own.

The build sandbox of `nix flake check` holds the same test suite, but it holds
another environment. Do not use it to find the cause of a test that fails there
and passes on a developer machine. Each run rebuilds every crate. Reproduce the
environment locally instead, and run the compiled test binary under `./target`
with the changed value:

| Difference | Local reproduction |
|---|---|
| The temporary directory is canonical. | `TMPDIR=/private/tmp/<name>` |
| The temporary directory path is long. | `TMPDIR=/private/tmp/<40 characters or more>` |
| The home directory is absent or unwritable. | `HOME=/homeless-shelter` |
| The state directory is absent. | Run without `XDG_STATE_HOME`. |
| The working directory is another directory. | Run the binary from another directory. |

Every test must pass under each value. Run `nix flake check` to confirm the
result, not to find the cause.

## Tests, Time, And Simulation

A test waits for an event or runs on a paused clock. It never waits for a
quiet time. The rules:

- A test of an in-memory service starts the Tokio clock paused
  (`#[tokio::test(start_paused = true)]`). A deadline then costs no real time.
  A silence probe ends as soon as every task is idle.
- A test that drives a real child process or a real file watcher keeps the real
  clock. So does a test with a blocking thread that holds the clock, unless it
  moves the paused clock with `advance`.
- A test waits for the result that it expects, and the nextest kill time stops a
  hung test. No test wraps a wait in a fixed window as a guard.
- A host or a test learns that a facade editor waits for nothing from
  `WorktreeEditor::has_outstanding_work`, not from a quiet time.
- Production code that only feeds a timer or a deadline reads
  `tokio::time::Instant`, so it follows the paused clock. A pure measurement,
  such as the elapsed time that the `kvim` loop hands to the session, reads
  `std::time::Instant`.

Four seeded simulators check the invariants that example tests cannot reach.
Each runs one seed to one exact run. It checks its invariants after every step.
It prints the failing seed and the last steps. Over all runs of the suite, a
"sometimes" check proves each fault class:

| Simulator | Crate | World | Invariants |
|---|---|---|---|
| `sim_tests` | `kvim-runtime` | the worker service, with jobs that park until a step releases them | one event for each accepted request, saturation exactly when every permit is held, no value for a cancelled optional job, the gate accepts only the newest request of a slot |
| `tests` | `kvim-language` | one language session over the in-memory server, which answers late, twice, with an error, or never | one outcome for each query, an applied answer belongs to the newest buffer revision, a stale query never reaches the server |
| `sim_tests` | `kvim-workspace` | one file on a real directory, with injected write failures and external writes | the disk holds the old text, the new text, or the first bytes of a write in place, a conflict changes nothing, a buffer counts as saved only after a committed save |
| `paged_simulation` | `kvim-core` | a file of a few pages that loads page by page, with pages that are not resident | the paged text equals the model and the rope in each conversion, a failed read or edit changes nothing, a snapshot keeps its text |

`KVIM_SIM_SEED=<seed>` replays one seed, and `KVIM_SIM_SEEDS=<count>` explores
the seeds 0 to `count - 1`. A seed that once failed joins the fixed list of its
simulator with the code revision that fixed it, and it stays there. The seed
count, the step count, and the fault rates are test parameters, not limits.
They rest on the states that the seeds reach (D-021). The simulators are test
code and ship in no build.

## Dependency Direction

The dependency direction is one-way, and Cargo enforces it:

| Layer | Crate | Depends on kvim crates |
|---|---|---|
| 0 | `kvim-keymap` | none |
| 0 | `kvim-fuzzy` | none |
| 0 | `kvim-path` | none |
| 0 | `kvim-settings` | none |
| 0 | `kvim-syntax` | none |
| 1 | `kvim-core` | None |
| 1 | `kvim-runtime` | `kvim-path` |
| 1 | `kvim-terminal` | `kvim-keymap` |
| 2 | `kvim-clipboard` | `kvim-core`, `kvim-runtime` |
| 2 | `kvim-input` | `kvim-keymap`, `kvim-settings` |
| 2 | `kvim-lsp` | `kvim-path` |
| 2 | `kvim-ui` | `kvim-keymap`, `kvim-fuzzy` |
| 3 | `kvim-editor` | `kvim-core`, `kvim-input`, `kvim-settings` |
| 3 | `kvim-language` | `kvim-lsp`, `kvim-path`, `kvim-settings`; grammar and editor features can also enable `kvim-core`, `kvim-runtime`, and `kvim-syntax` |
| 3 | `kvim-workspace` | `kvim-core`, `kvim-fuzzy`, `kvim-path`, `kvim-runtime`, `kvim-settings`, `kvim-ui` |
| 4 | `kvim-tui` | `kvim-clipboard`, `kvim-core`, `kvim-editor`, `kvim-fuzzy`, `kvim-input`, `kvim-language`, `kvim-path`, `kvim-runtime`, `kvim-settings`, `kvim-terminal`, `kvim-ui`, `kvim-workspace` |
| 5 | `kvim-embed` | `kvim-core`, `kvim-editor`, `kvim-input`, `kvim-keymap`, `kvim-language`, `kvim-lsp`, `kvim-path`, `kvim-runtime`, `kvim-settings`, `kvim-tui`, `kvim-ui`, `kvim-workspace` |
| 6 | `kvim` | `kvim-embed`, `kvim-input`, `kvim-path`, `kvim-settings`, `kvim-terminal` |

External dependencies do not change the layer number. The default
`kvim-embed` path uses ratatui directly for its small plain-text memory view.
The workspace disables ratatui default features because the default enables a
crossterm backend. Rendering into a caller-owned `Buffer` needs no backend.
`kvim-ui` and `kvim-tui` compile against this backend-neutral API. The
standalone binary enables ratatui's `crossterm` feature at its composition
root. This keeps terminal lifecycle and crossterm ownership outside the memory
facade. The facade reuses `kvim-editor` viewport and modal state. Its
`worktree` feature privately adapts `kvim-tui` and owns its Tokio executor.
Grammar features imply `worktree` and forward to the matching `kvim-tui`
language feature. The default dependency closure remains unchanged. `kvim-ui`
owns ratatui geometry and rendering. No syntax-only consumer compiles LSP,
ratatui, or the editor.

The headless `kvim-language` path depends on `kvim-lsp`, `kvim-path`, and
`kvim-settings`. Select it with `--no-default-features`. The default
`editor-services` feature preserves existing editor consumers. Every grammar
feature implies `editor-services`. The headless path does not enable
`kvim-syntax`, Tree-sitter, `kvim-core`, `kvim-runtime`, markup, editor, TUI,
terminal, or rendering dependencies.

`kvim-tui` keeps its dependency on `kvim-terminal`. The edge carries the
`TerminalEvent` value alone. Its pointer payload uses the terminal-neutral
values that `kvim-keymap` owns. `Session`, the standalone presentation adapter,
applies one normalized event as one pure transition. `kvim-tui` owns no terminal
lifecycle code. It has no raw mode, no alternate screen, no event stream, no
signal handler, no panic hook, and no write to standard output. A structural
test in `kvim-tui` proves that no module of that crate names such an owner. A
structural test in `kvim` proves that its terminal loop holds every one of them.

The alternative was to move `TerminalEvent` down into `kvim-keymap` and leave
the crossterm conversion in `kvim-terminal`. That move is refused, because the
value carries `Resize`, which is a terminal fact and not a key fact. A keymap
crate that named it would own two charters. The accepted cost is that a worktree facade compiles the terminal adapter
privately through `kvim-tui`. Public facade signatures and default facade
builds still name no terminal type and compile no crossterm dependency.

`kvim-ui` depends on `kvim-keymap` because `WorkspaceComposer` holds one shared
`Resolver` and reads one published `InputContextSnapshot` for each surface. For
composed hosts, `WorkspaceComposer::reduce` handles plain `Backspace` in this
order: open overlay, pending prompt, pending which-key sequence, then ordinary
resolver dispatch. Overlay and prompt ownership beat pending-prefix back
navigation even if those states unexpectedly coexist, so prompt-specific
empty-`Backspace` policy remains intact. The composer performs this narrow
resolver mutation internally and publishes no general `step_back` or mutable
resolver API. `WhichKeyOverlay` remains presentation-only; it owns no pending
input or physical key arbitration. The split tree, the sidebar, and the
which-key widget still name no keymap type. So a consumer of those parts alone
compiles no dispatch code that it does not use.

`kvim-ui` depends on `kvim-fuzzy` because `Selector<R>` ranks its candidates
through `kvim_fuzzy::rank`. `kvim-fuzzy` is layer 0 and depends on no other kvim
crate, so the edge adds no cycle. No other module of `kvim-ui` compiles ranking
code that it does not use.

`kvim-workspace` depends on `kvim-ui` because `Picker` holds one
`Selector<usize>` for its query, its ranking, its match list, and its
selection. `kvim-ui` is layer 2 and `kvim-workspace` is layer 3, so the edge
adds no cycle. The workspace crate does not re-export or wrap `kvim-fuzzy`.
Consumers that score or rank their own candidates use the supported
`kvim-fuzzy` package directly. Command-line completion in `kvim-tui` also calls
`kvim_fuzzy::rank` directly over borrowed workspace candidates.

`kvim-runtime` depends on `kvim-path` only for the portable filesystem watcher.
The watcher uses one caller-supplied worktree capability for registration reads
and event validation. The ambient path required by `notify` stays inside that
portable boundary.

`kvim-clipboard` has one consumer. `kvim-tui` mirrors the unnamed register into
the system clipboard, and it reads the selected commands for the host report.
Both reach the platform through the same selection, so no module above the
crate names a clipboard command. A host grants one `ClipboardAccess` policy
instead, and the binary grants `ClipboardAccess::System`. See
[`clipboard.md`](clipboard.md).

The binary is the standalone composition root. An external host is another
composition root and constructs only the public capabilities that it uses.

Do not add a reverse dependency. Move a shared type to the lowest charter that
owns its meaning. A reverse dependency is a Cargo cycle, so it fails the build.

## External Consumption

The supported external packages are `kvim-path`, `kvim-fuzzy`, `kvim-core`,
`kvim-settings`, `kvim-keymap`, `kvim-input`, `kvim-editor`, `kvim-syntax`,
`kvim-lsp`, `kvim-language`, `kvim-ui`, and `kvim-embed`. `kvim-language` is a
supported package for grammar-free service discovery and headless diagnostics
composition. It is not an editor facade. `kvim-embed` remains the only
supported high-level editor facade. `kvim-tui` is an internal presentation
implementation. Its hidden adapter module is not a compatibility contract and
exists only for `kvim-embed`.

`kvim-embed` defaults to an empty feature set and compiles only the in-memory
editor. Its default dependency closure contains no `kvim-tui`, `kvim-runtime`,
`kvim-language`, `kvim-lsp`, `kvim-workspace`, `kvim-path`, `kvim-terminal`,
Tokio, crossterm, notify, or cap-std. The in-memory editor reuses the lower
modal state and viewport. Its small plain-text painter remains local because
the full worktree renderer is structurally tied to worktree and language state.
This avoids a reverse dependency and avoids duplicating that full renderer.
The optional worktree facade can publish a boolean aggregate of loaded-buffer
modification state. `kvim-workspace::Buffers` owns that bounded pure predicate;
the facade forwards only the answer and exposes no buffer internals.

`kvim-input` publishes `Command`, the semantic reducer, and the binding preset,
so its action list is public. A consumer that resolves keys itself reads the
resolved command, count, and register name from it. `kvim-editor` publishes the
modal editing state over one `TextBuffer`. So a consumer can put a real Vim
buffer behind its own text field without the terminal session.

`kvim-input` also publishes the edit vocabulary of one prompt line. `PromptEdit`
names every edit that an open prompt takes. `PromptEdit::of_command` turns a
resolved command into that edit. So a host that draws its own prompt line
reaches the same vocabulary that kvim uses. The vocabulary holds the two text
edits, the two completion edits, `Accept`, `Cancel`, and six cursor motions.
They are one character each way, one word each way, and each end of the line.
The preset binds the motions in the prompt scope alone, over the arrow keys,
`Home`, `End`, and the readline chords `Ctrl-B`, `Ctrl-F`, `Ctrl-A`, and
`Ctrl-E`. A host that binds one of those chords in its own global scope wins
that key. The resolver walks a global scope before a focused one. Such a host
keeps the plain key of the same motion. `kvim-input` publishes the line that
those edits edit as well. `EditedLine` holds one text and one cursor counted in
characters. It owns every edit that applies at that cursor, so a host holds the
verbs and the noun. `EditedLine::apply` reports one `LineChange`, and the
caller-owned edits report `Deferred`, because a candidate list and a prompt
belong to the host. The line names no prompt kind and no completion. The prompt
of kvim is that line plus its kind and its candidate list.
`kvim_workspace::Picker` is one `kvim_ui::Selector` plus the file vocabulary in
the same way. [`input-actions.md`](input-actions.md) owns the prompt line and
its keys.

`kvim-fuzzy` holds the ranking rule alone: `score_candidate` scores one
candidate against one query, and `rank` turns those scores into one ordered list
of source indexes. A host that ranks a list of its own values takes either
without the file, buffer, and picker charter of `kvim-workspace`. That crate is
not a supported package. `kvim-ui` publishes `Selector<R>` over that same rule.
A host that also wants the bounded query, candidate, match, and selection
mechanics takes `kvim-ui` instead of calling `kvim-fuzzy` directly.

`kvim-ui` also publishes `LineInput`, the presentation of one edited line.
The caller supplies a prefix, text, a validated byte cursor, and semantic
ratatui styles. The painter writes no cursor glyph. It returns the terminal
`Position` where the host places its real cursor. Text that exceeds the row
scrolls horizontally on character boundaries, so the cursor stays visible and
a wide character is never cut. The API names no prompt kind and depends on no
input crate. A host passes `EditedLine::text()` and
`EditedLine::cursor_offset()` without creating a `kvim-ui` to `kvim-input`
dependency. [`windows.md`](windows.md) owns the painting and geometry rule.

`kvim-ui` also publishes the adaptive split rule. `WindowTree::adaptive_orientation`
takes the sense of the command, `AdaptiveSplit`, and a caller-supplied ratio, and
answers the orientation that the command selects. A host that binds an adaptive
split key reaches the same rule that kvim uses, without depending on
`kvim-settings`. [`windows.md`](windows.md) owns the rule.

`kvim-ui` also publishes the borders of one layout and the rule that moves them.
`WindowLayout::borders` names every visible split and sidebar edge as a
`BorderPlacement`, which carries an opaque stable `BorderId`, an `Orientation`,
and a one-cell hit area. `CompositionLayout::borders` forwards the same
placements. `WindowTree::resize_border` and `WorkspaceComposer::resize_border`
move one named border by an absolute cell delta, and the focus takes no part in
the move. A host that drags a divider with a pointer, or binds its own resize
key, therefore reaches the rule that kvim uses. It writes no second geometry of
its own. [`windows.md`](windows.md) owns the rule.

`kvim-ui` also publishes the tree mechanics of one sidebar. `SidebarRow<R>`
carries a depth, a collapsed flag, and a section index, through `with_depth`,
`with_collapsed`, and `with_section`. `SidebarState<R>` hides a collapsed
subtree and a collapsed section from every motion, from the placements, and from
the line count. `set_sections` holds the collapsed flag of each section.
`sidebar_guides` draws the indent guides of one row, over the
`SIDEBAR_GUIDE_TRUNK`, `SIDEBAR_GUIDE_ELBOW`, and `SIDEBAR_GUIDE_BLANK`
constants. The depth, the section count, and the row count have no bound of
their own. A host supplies the row identities and the meaning. It writes no
indent rule, no collapse rule, and no motion rule of its own.
[`windows.md`](windows.md) owns these rules.

`kvim-ui` also publishes the one scroll rule of every bounded list.
`ListWindow::reconciled` is that rule, as a pure function that stores nothing.
`ListViewport` is the stateful shell over it. It owns a height, a scroll margin,
and the last answer. It keeps a selected item inside the window without
scrolling past the end of the list. `ListItem` is the measure of one item.
`ListItem::single` builds a list of one line for each item, so a uniform list is
the simple case of the same rule. `ListPlacement` names the visible part of one
item and carries no host identity. The total line count is a saturating `u32`.
`SidebarState<R>` and `Selector<R>` each hold one viewport. So a host paints a
bounded sidebar or a bounded picker without writing an offset rule of its own.
Both also publish `window_for_height`, which answers one window through a shared
reference for a height that the caller supplies at draw time. So a host whose
frame builder holds its state by shared reference reads the window without a
mutable borrow. [`windows.md`](windows.md) owns the rule.

`ListMotion` is the one motion type that both lists answer. It replaces
`SidebarMotion`, which is gone from the public surface with no alias, and a host
renames its import. `ListMotion::ToRow` names a row of the row space of the list
that receives it. The two lists keep different row spaces, so a host reads that
section before it reuses one value across both. `Selector::apply_motion` answers
every variant, so a host picker reaches the last row and jumps to a row exactly
as a host sidebar does.

`ListMotion::Parent` climbs to the nearest earlier row of a smaller depth that a
reader can select. So a host tree binds one key and writes no depth scan.
`parent_row` publishes that climb as a pure function over one iterator of
`ParentScanRow`. That type names the depth, the section, and the selectable
state of one row. One iterator refuses a short or misordered argument that three
parallel slices would accept, and neither caller allocates. `SidebarState<R>`
answers the motion, `kvim_workspace::FileTree::select_parent` calls the same
rule, and `Selector<R>` keeps its row, because a match list carries no depth.
[`windows.md`](windows.md) owns the rule.

`Selector<R>` publishes that window beside its ranking. `set_height_rows`,
`set_scroll_margin`, `first_line`, `total_lines`, and `placements` read or
write the one viewport, and one `SelectorPlacement` names the row position and
the matched candidate. `candidates_len` returns the number of held candidates,
so a host separates a list with no candidate from a query that keeps nothing.
The two cases show different text.

`WhichKeyOverlay` pages a list that outgrows its frame. `at_page` consumes and
returns the overlay, so a page and the rows it pages stay one value. `render`
answers one `WhichKeyPlacement`. It names the drawn rows, the size of the
complete list, the drawn page, and the number of pages. One page is one full
frame of columns, so the pages reach every row exactly once.
`WhichKeyOverlayRow` is the drawn row. It replaces `kvim_ui::WhichKeyHint`,
which is gone with no alias, because `kvim_keymap::WhichKeyHint` keeps that name
for what a key reaches. The row carries two independent facts.
`WhichKeyOverlayRow::icon` marks the table that holds the key.
`WhichKeyOverlayRow::key_style` marks whether the key continues the pending
sequence or abandons it. Both fields are public, so a struct literal outside
this repository names the new one. `WhichKeyOverlay` draws a footer on its last
row instead of a title on its first one. `WhichKeyOverlay::new` therefore takes
one `WhichKeyFooter` where it took a title text, and one `WhichKeyMarker` beside
the hints. `WhichKeyFooter` carries the breadcrumb of the pressed keys and a
legend of `WhichKeyLegendEntry` values, the legend has no bound of its own.
`WhichKeyStyles` drops `title` and gains `note`, `breadcrumb`, `legend_key`, and
`legend_action`, because the footer paints three parts in three styles. The
widget keeps one constructor: the top-title layout is gone rather than kept
beside the footer layout, so one layout rule serves every host. Every hint row
also moves up by the row that the title held, so a host that recorded row
coordinates across versions reads new ones. That is a behavior change and not an
API change, because `WhichKeyPlacement` still reports the exact cells. Since
kvim is before its first release, this break takes the obligations of the
stability section below. They are updated rustdoc and an updated dedicated
example, and no version increase and no migration note.

`WhichKeyOverlay::placement_for` answers that same `WhichKeyPlacement` from the
hints and the body rectangle, without a buffer and without a mutable borrow. So
a host that writes "page 1 of 2" into a footer reads the count before it draws.
`WhichKeyPlacement::rows` publishes one `WhichKeyRowPlacement` for each visible
row. Each placement carries the source hint index and the exact clipped,
half-open row rectangle used by rendering. Empty and too-small layouts publish
no row placement. `WhichKeyPlacement::row_at` uses those rectangles for pointer
hit-testing. Both entry points call one private geometry, so one capacity rule
remains. [`input-actions.md`](input-actions.md) owns these rules.

`kvim-ui` also publishes the shedding rule of every one-row band. `ChromeBand`
holds a list of `BandSegment`. Each segment carries the text that the caller
already rendered, one `BandSide` for the edge that it sits against, and one
`BandRank`. `ChromeBand::placements` answers one `BandPlacement` for each kept
segment. A band that cannot hold every segment sheds the lowest rank first. The
highest rank survives every shed. Two segments of one rank shed the later one
first. The list has no bound of its own, and `ChromeBand::new` takes any list.
The band names no subject, no color, and no glyph, so a host fills it with its
own parts and keeps kvim's precedence. The statusline and the winbar of kvim
draw through the same band, so no second shedding rule exists.
[`windows.md`](windows.md) owns the rule.

`kvim-ui` owns generic dialog state, bounded validation, deterministic layout,
rendering, exact popup and choice placements, and pointer hit-testing. A dialog
is action-agnostic. It carries bounded question text, optional bounded body
lines, named choices, caller-owned stable choice identities, direct keys, and
safe default and cancel identities. It publishes the `Rect` used to paint the
popup and one exact `Rect` for every visible choice. It returns the caller's
choice identity and never names a Kvim action. The dialog uses only supplied
values and semantic styles, so it remains deterministic and host-neutral.

`kvim-embed` publishes the supported host lifecycle for opening, rendering,
driving, and answering one dialog through an editor facade. It exposes no
internal session type or Kvim action. `kvim-tui` adapts that surface for the
standalone editor and keeps `ConfirmedAction` private. It maps the affirmative
choice to destructive continuations only after the dialog answers.

A host may use `kvim_ui::Dialog` directly to draw host chrome. That direct use
owns only host chrome and its action-agnostic dialog state. The default
presentation remains the centered confirmation popup. A host can explicitly
select the full-width, top-aligned vertical panel for a host-owned region.
That panel wraps bounded choice labels and descriptions and publishes each
complete choice-row rectangle. A typed background treatment selects body
dimming or preservation. A dialog attached to an editor keeps its open, input,
answer, and invalidation lifecycle in `kvim-embed`.

For each host-owned surface, Kvim owns the semantic state and the geometry used
to draw it. Kvim publishes bounded snapshots of the state and current
placements when a host must draw that surface. A host consumes those values and
does not reconstruct state or geometry from a private painter. A snapshot and a
placement describe current state only. A later state or layout change can
invalidate them.

`kvim-embed::WorktreeBindingModel` composes bounded host and kvim contributions
into that generic registry. It projects editor host-leader contributions only
into Normal, Visual, and sidebar scopes. Literal and internal pending contexts
retain kvim ownership. Explicit bounded overrides select one addressed host or
editor winner for duplicate and strict-prefix conflicts. The model rejects
stale, ambiguous, contradictory, or uncovered overrides without using
registration order. It validates the facade context by requiring its reserved
escape key to complete one host-global command. It then projects the picker
overlay intact. It publishes bounded owner and semantic group labels while
leaving resolution and hint generation in `kvim-keymap`. `Resolver::which_key`
returns one `WhichKeyView`, and `WhichKeyView::hints` reports the hints of every
scope that extends the pending prefix. Each hint names its own scope.
`WhichKeyView::interruptions` reports the complete one-key bindings of every
scope that precedes the scope owning that prefix. So an overlay names the keys
that abandon the sequence beside the keys that continue it.
`Resolver::idle_which_key` lists the top-level bindings of every scope of one
context, with no pending prefix, so a host-global escape stays discoverable.
`Registry::all_bindings` yields every `(scope, KeySequence, BoundCommand)`
triple of one registry. So a host takes kvim's preset without walking the scopes
itself. [`input-actions.md`](input-actions.md) owns the resolution order, and
[`embedding.md`](embedding.md) owns the host recipe.

`kvim-keymap` also publishes `Dispatch::Interrupted`, and `kvim-ui` carries it
to a host as `Composition::Interrupted`. A complete binding of a preceding
scope cancels a pending key sequence and runs, so a host-global escape leaves a
focused surface at any moment. The outcome names the owner and the command. The
resolver drops its key prefix alone, so the host resets the named surface
before it runs the command. Every consumer matches the enum, so a host that
ignores the outcome does not compile.
[`input-actions.md`](input-actions.md) owns the rule, and
[`embedding.md`](embedding.md) owns the host contract.

`kvim-keymap` also publishes `UnboundInput` on `InputContextSnapshot`, beside
`TextFallback`. A scope that waits for one answer it does not bind declares
`UnboundInput::Cancels`. So input that no binding, no extension, no
interruption, and no text fallback took ends that scope. The default is
`UnboundInput::Ignored`, so a present host keeps its behavior. The resolver
answers a cancelling scope with `Dispatch::Cancelled`. `kvim-ui` carries it to a
host as `Composition::Cancelled`, which names the surface and no command.
`BindingScope::RegisterSelection` of kvim declares the rule instead of holding a
special case outside the registry. [`input-actions.md`](input-actions.md) owns
the rule, and [`embedding.md`](embedding.md) owns the host contract.

The internal presentation implementation renders one built-in file sidebar.
The supported `WorktreeEditor` facade renders that sidebar when presentation
ownership is `Embedded`. When ownership is `HostOwned`, it publishes bounded
semantic rows and accepts semantic sidebar commands. It never accepts host rows
and never merges the host tree with the editor tree. Generic sidebar state and
rendering remain public component APIs of `kvim-ui`. The host can start an
addressed bounded search, draw `FileSidebarLabelMatch` spans, move to the next
or previous match, and end the accepted search. It records only the visible
sidebar body geometry. Kvim derives half-page and full-page movement from that
geometry. Search identities reject stale or wrong-editor operations before
mutation. The search prompt remains independent of command-line presentation
ownership. Embedded sidebar ownership rejects this host operation path.

The built-in sidebar keeps its selection mark only while the sidebar has focus.
When a long label reaches the fixed right-edge Git mark, its final three visible
text cells fade toward the row background. This behavior remains internal to the
complete rendered surface. [`embedding.md`](embedding.md) owns the behavior,
and [`windows.md`](windows.md) owns the mark rule.

The lower-level candidate-menu model and painter remain component APIs of
`kvim-tui`. They are not payloads of the supported high-level facade.

The embedded facade also publishes the candidate menu of one prompt line.
`LineCompletion` is the model. `CompletionCycle` names the direction of the key
that opened it. `CompletionOutcome` reports whether one candidate answered the
line alone. `draw_completion_menu` paints the model. `COMPLETION_ROWS_MAX` and
`COMPLETION_COLUMNS_MAX` bound the rows and the width, and the menu scrolls over
a candidate list of any length. The model holds the line without its prompt
prefix, so no row repeats a prefix that the prompt itself paints. The command
line of kvim draws through the same call, so no second appearance exists. The
menu is no `Selector`. A selector ranks against a query and stops at both ends.
A menu wraps at both ends and restores the typed text on a cancel. So the facade
publishes two types. [`windows.md`](windows.md) owns the placement rule.

`WorktreeEditor::mode` answers the editing mode of one editor. A host that names
the mode in a band of its own reads this value. `WorktreeEditor::input_context`
answers the scope that owns the keys instead, so it names a prompt, a sidebar,
or a picker while one of those reads them. The two answer different questions. A
host that read the scope alone would lose its mode label whenever a prompt
opened. [`embedding.md`](embedding.md) owns the host contract.

`kvim-core` and `kvim-settings` are the vocabulary of those signatures.
`TextBuffer`, `EditTransaction`, the coordinate types, `FileSettings`, and
`EditorSettings` all appear in a public parameter or return value. So a consumer
cannot use the editor or the embedded facade without naming both packages.

Unsaved-edit recovery belongs to file-backed `WorktreeEditor` buffers. The
workspace layer owns versioned atomic records, their baseline and UTF-8
validation, and record cleanup. The worktree session owns immediate checkpoint
coalescing and applies recovery decisions as editor transitions. `kvim-embed`
owns the facade recovery identity, typed event, and addressed decision boundary.
A record is bounded by the realized file and recovery text limits. Each buffer
holds one active write and one newest pending revision. The private runtime
keeps checkpoint work off the host loop and drains accepted writes during
shutdown. `MemoryEditor` stays in-memory and has no recovery dependency,
record, event, or filesystem operation. [`files.md`](files.md),
[`responsiveness.md`](responsiveness.md), [`settings.md`](settings.md), and
[`embedding.md`](embedding.md) own the detailed contract.

Each public crate supports a revision-pinned Cargo Git dependency from another
repository. It requires no shared parent workspace. Every normal dependency of
a public crate is available at the same Git revision or from crates.io. A public
crate must not depend on an unpublished path outside this repository or on a
test-support feature.

The public and workspace minimum supported Rust version (MSRV) is Rust 1.94.1.
`[workspace.package].rust-version` records this minimum. The development and
release toolchain remains Rust 1.97.1 in `rust-toolchain.toml`. Continuous
integration compiles and tests the library workspace separately with Rust
1.94.1. The `msrv` development shell of `flake.nix` supplies that toolchain,
so a developer can run the same check locally.

Public ratatui signatures use workspace ratatui 0.29 types. External consumer
checks use the same compatible release. Public feature crates remain at version
`0.1`.

kvim is before its first release. A consumer pins one revision of the Git
repository, so a version number signals nothing to it yet. A breaking facade
change therefore needs updated rustdoc and an updated dedicated example, and it
needs no version increase. A source-breaking change to a supported lower-level
package also needs a migration note before the change is complete. Replacing
the public field-style LSP process constructor with validated constructors is
such a change. The change that breaks the constructor must write that note once the
final public names are known.

From that release, a breaking facade change requires a workspace minor-version
increase, a migration note, updated rustdoc, and an updated dedicated example. A
patch release must not intentionally break a documented public facade.

### Migration Notes

- `kvim_language::LanguageOutcome` adds `Refused`, `PullFailed`, and `Load`, and
  every pending request now ends with one outcome. `kvim_lsp::LspBound` adds
  `OutgoingMessageBytes`, and `kvim_lsp::RpcResponseError` adds `data`.
  `kvim_tui::LanguageRequest` adds `Saved`.
  [`language-services.md`](language-services.md) holds the steps of each change.
- `kvim_core::FinalLineEnding`, `TextBuffer::final_line_ending`, and
  `TextBuffer::set_final_line_ending` are removed. A save writes
  `TextBuffer::file_content`, which ends text that is not empty with a line
  ending. `TextBuffer::added_line_ending` names the ending that the load added.
  The byte limit counts that ending (D-012).
- `kvim_embed::WorktreeInput` adds `FocusGained`, and `kvim_terminal::TerminalEvent`
  adds `FocusGained`. A host forwards the focus-gained event of its terminal, and the
  editor checks its loaded files against the disk. `kvim_terminal::RestoreStep` adds
  `FocusReporting`.
- Slice 27 removes limits that no anchor supported. Each removed item below is gone from
  the public API, and a consumer that named it drops the use:
  - `kvim_core`: `TRANSACTION_CHANGES_MAX`, `INDENT_COLUMNS_MAX`, and
    `TransactionError::TooManyChanges`.
  - `kvim_editor`: `SEARCH_QUERY_CHARS_MAX`, `SearchError::TooLong`,
    `TEXT_OBJECT_SCAN_CHARS_MAX`, and `INSERT_TEXT_BYTES_MAX`. A literal insert above
    64 KiB is no longer `kvim_embed::LiteralOutcome::Rejected`; only the buffer limit
    rejects it. `CommandOutcome` adds `RegisterRejected`, which a register limit reports.
    `Rejected` now means the buffer limit alone.
  - `kvim_keymap`: `PASTE_BYTES_MAX` (also re-exported by `kvim_terminal`),
    `PasteError::TooLong`, `BINDINGS_MAX`, `SCOPES_MAX`, `COMMAND_ID_BYTES_MAX`,
    `COMMAND_LABEL_BYTES_MAX`, `POINTER_EVENTS_COALESCE_MAX`,
    `PointerWheelError::TooManyTicks`, and the `RegistryError` variants `TooManyScopes`,
    `TooManyBindings`, `CommandIdTooLong`, and `CommandLabelTooLong`. A key sequence holds
    up to 50 keys (`SEQUENCE_KEYS_MAX`, and `PENDING_KEYS_MAX` in `kvim_settings`).
  - `kvim_input`: `COMMAND_LINE_CHARS_MAX`, `CommandLineError::TooLong`,
    `BINDING_MANIFEST_ENTRIES_MAX`, `BINDING_OVERRIDES_MAX`, `BINDING_REPLACEMENTS_MAX`, and
    the `BindingProfileError` variants `TooManyOverrides` and `TooManyReplacements`.
  - `kvim_ui`: `LINE_INPUT_PREFIX_CHARS_MAX`, `LINE_INPUT_TEXT_CHARS_MAX`, and the
    `LineInputError` variants `PrefixChars` and `TextChars`.
  - `kvim_settings`: `MOUSE_SCROLL_ROWS_MAX`, `MOUSE_DOUBLE_CLICK_INTERVAL_MAX`, and
    `SettingsError::InvalidDuration`. `COUNT_MAX` is 999,999,999, and a larger count runs
    as that value.
  - `kvim_embed`: `WorktreeHostScope::new` returns `Self`, and `WorktreeHostScopeError` is
    removed. The constants `WORKTREE_HOST_BINDINGS_MAX`, `WORKTREE_HOST_SCOPES_MAX`,
    `WORKTREE_BINDING_OVERRIDES_MAX`, `WORKTREE_OWNER_LABEL_BYTES_MAX`, and
    `WORKTREE_GROUP_LABEL_BYTES_MAX` are removed. So are the `OwnerLabelTooLong` and
    `GroupLabelTooLong` variants of `WorktreeHostBindingError`, and the `TooManyHostBindings`,
    `TooManyOverrides`, `OwnerLabelTooLong`, `GroupLabelTooLong`, and `TooManyProjectedBindings`
    variants of `WorktreeBindingCompositionError`. A host clips its owner and group labels
    itself. The `SequenceTooLong` variants stay, with the limit of 50 keys.
    `EditorCommandSessionError::InvalidCompletion` is no longer raised for a line above 1,024
    characters.
- Slice 29 removes more limits that no anchor supported:
  - `kvim_core`: `UNDO_HISTORY_BYTES_MAX`. The undo history keeps up to
    `UNDO_HISTORY_ENTRIES_MAX` steps, whatever the bytes of their text.
  - `kvim_workspace`: `BUFFERS_MAX`, `RELOAD_TARGETS_MAX`, `RECOVERY_FAILURES_MAX`,
    `INDETERMINATE_PATHS_MAX`, and `IndeterminateLimitError`. `Indeterminate::new` returns
    `Self`. `Buffers::insert` returns `None` only when the 32-bit identity counter is
    spent. `RECOVERY_NAMES_MAX` is a `u16` with the value 588, `UndecidedRecord` indexes
    use `u16`, and `RECOVERY_RECORD_BYTES_MAX` is `RECOVERY_BYTES_MAX` plus the 76-byte
    header plus `WORKTREE_PATH_BYTES_MAX`. The header constant counted 68 bytes before; the
    layout holds 76.
  -  `kvim_ui` constants:
    - `WINDOWS_MAX`, `SPLIT_DEPTH_MAX`, `COMPOSED_SURFACES_MAX`,
      `SIDEBAR_WIDTH_MAX_CELLS`, `LIST_VIEWPORT_LINES_MAX`
    - `SIDEBAR_ROWS_MAX`, `SIDEBAR_ROW_LINES_MAX`, `SIDEBAR_ROW_DEPTH_MAX`,
      `SIDEBAR_SECTIONS_MAX`, `SIDEBAR_LABEL_CHARS_MAX`,
      `SIDEBAR_ACTION_CHARS_MAX`, `SIDEBAR_ROW_DRAWS_MAX`
    - `TABS_MAX`, `BAND_SEGMENTS_MAX`, `WHICH_KEY_HINTS_MAX`,
      `WHICH_KEY_TEXT_CHARS_MAX`, `WHICH_KEY_LEGEND_ENTRIES_MAX`
    - The `DIALOG_QUESTION_CHARS_MAX`, `DIALOG_BODY_LINES_MAX`,
      `DIALOG_BODY_LINE_CHARS_MAX`, `DIALOG_CHOICES_MAX`,
      `DIALOG_CHOICE_LABEL_CHARS_MAX`, `DIALOG_CHOICE_DESCRIPTION_CHARS_MAX`,
      and `DIALOG_DIRECT_KEYS_MAX` constants
    - `kvim_embed` also drops its re-exports of the `DIALOG_*` ones, and
      `kvim_embed` and `kvim_tui` drop `FILE_SIDEBAR_ROWS_MAX` and
      `FILE_SIDEBAR_LABEL_CHARS_MAX`.
  -  `kvim_tui` and `kvim_embed`: `EDITOR_EVENTS_MAX`, `EVENT_CAPACITY_MAX`,
    `ROW_SCAN_CHARS_MAX` (never public), `MESSAGE_CHARS_MAX`,
    `FILE_SIDEBAR_ROWS_MAX`, and `FILE_SIDEBAR_LABEL_CHARS_MAX`. The event queue
    has no fixed size. So the `Saturated` variants of `kvim_tui::Refusal`,
    `FileSidebarClipboardRefusal`, `WorktreeRefusal`, `WorktreeRecoveryError`,
    and the recovery decision error are gone. No save, mutation, or paste is
    refused for a full queue. `SOURCE_CHANGE_RANGES_MAX`,
    `SOURCE_ANNOTATIONS_MAX`, `SOURCE_ANNOTATION_MESSAGE_CHARS_MAX`, and the
    `TooMany` and `Message` variants of the source build errors are gone,
    `SourceAnnotation::new` returns `Self`, and `SOURCE_LINE_MAX` is
    2,147,483,647. A row, a message, and a log entry keep every character, and
    the log keeps 500 entries.
  -  `kvim_ui` errors:
    - `SplitError::WindowLimit` and `DepthLimit`
    - `TabError` (the type: `TabStrip::open` returns `()`, and a label above
      `TAB_LABEL_CHARS_MAX` keeps its start and ends in the new
      `TAB_LABEL_CLIP_MARK`)
    - `BandError` (the type)
    - `WhichKeyError::Hints`, `Text`, and `Legend`
    - `SidebarError::Rows`, `RowHeight`, `Depth`, `Sections`, `Label`, and
      `VisibleOutput`
    - `DialogError::QuestionChars`, `BodyLines`, `BodyLineChars`, `Choices`,
      `ChoiceLabelChars`, and `ChoiceDescriptionChars`
    - `SidebarError::Action` loses `max`.
  -  `kvim_ui` signatures: `ChromeBand::new` returns `Self`,
    `WhichKeyOverlay::new` returns `Self`, and `SidebarState::set_rows` and
    `set_sections` return `()`. A caller drops its `?` or `expect`. The window
    tree, the sidebar, the dialog, the tab strip, and the overlay clip or page
    what they draw. A window split stops only at `SplitError::AreaTooSmall`.
    Every walk of the window tree uses a loop with its own stack. The child
    links drop, clone, and compare without recursion, so a deep tree needs no
    call stack.
  - `kvim_workspace`: `GIT_STATUS_ENTRIES_MAX`, `GIT_STATUS_OUTPUT_BYTES_MAX`,
    `GIT_STATUS_DEADLINE`, and `GIT_PATH_DEPTH_MAX`. A status read keeps every record, has
    no byte bound and no deadline, and `GIT_PREFIX_OUTPUT_BYTES_MAX` is
    `WORKTREE_PATH_BYTES_MAX + 1`.
- `kvim_embed::MemoryEditor::text` returns the text that a save writes, so it
  ends with a line ending also when the host text had none. A host text that
  would pass the byte limit with that ending is refused (D-012).
- `kvim_editor::RegisterValue` ends each line with LF. `linewise`, `blockwise`,
  `block_lines`, `repeated`, `appended`, and `Registers::write` no longer take a
  line ending (D-012).
- The line numbers of a `kvim_lsp::DocumentPosition` follow the protocol, which
  also ends a line at a lone carriage return (D-012).
- The `ropey` features `cr_lines` and `unicode_lines` must stay disabled in a
  build that holds kvim. `kvim-core` asserts it (D-012).
-  Input now also waits while a file loads and while a save that closes a window
  runs. A host input in that time answers as applied. A request that it produces
  later, such as `OpenCommandLine` or `FocusBoundary`, does not reach the
  caller. A host calls its dispatch step after each completion, which runs the
  held input. [`input-actions.md`](input-actions.md#held-input) owns the rule
  (D-012, D-017).
- `WorktreeEditorBuilder::recovery_state_directory` is now
  `WorktreeEditorBuilder::state_directory`. The directory holds the persistent
  undo files and the recovery records. A host that sets no directory now gets
  no persistent undo. Before, the editor took the undo location from the
  environment. To keep existing undo files, pass the directory that the
  [location rule](files.md#location) of the `kvim` binary selects (D-012).
- `kvim_input::CommandLineCommand` has the variants `QuitAll` and
  `QuitAllDiscard`, and `kvim_embed::EditorCommandId` has the variants of the
  same names. They serve `:qa` and `:qa!`. A host that matches either enum adds
  the two arms (D-012).
- A close of a window in `kvim_ui::WindowTree` or `WorkspaceComposer` can move
  the focus to another window than before. The focus now goes to the neighbor
  before the closed window. [`windows.md`](windows.md) owns the rule (D-012).
- `:q` on the last window of the editor asks no question. It refuses and names
  the unsaved buffer. A host that sent `y` to that question removes that key
  (D-003, D-012).
- The file-sidebar header no longer reads `HOME`. A host that wants the `~`
  abbreviation sets `WorktreeEditorBuilder::home_directory` (D-012).
- `kvim_editor::EditingState` holds no waiting operator.
  `EditingState::pending_operator` and `CommandOutcome::OperatorPending` are
  gone. An operator command without a Visual selection returns
  `CommandOutcome::OperatorAborted`. A host that applies operators calls
  `EditingState::apply_operator` with a `PendingOperator` and the target.
  `kvim_input::SemanticOperation` and `kvim_input::Resolution::Command` have the
  field `operator`, which names that value. `Operator` now lives in
  `kvim-input`, and `kvim-editor` re-exports it. `Resolver::cancel` and
  `Resolver::unsupported` return no `ReturnToNormal` command (D-012).
- A host that sends commands to a session or a facade editor keeps the operator
  command followed by its target. A command that is no target, such as a save,
  now drops the waiting operator before it runs.
  `kvim_input::Command::targets_operator` names the targets (D-012).
- `WorktreeEditor::decide_recovery` returns `Result<(), WorktreeRecoveryError>`.
  The outcome arrives later as `WorktreeEvent::RecoveryDecided`, so a host that
  matches `WorktreeEvent` adds that arm (D-012, D-019).
- `WorktreeRecoveryStatus::Stale` is now `FileChanged` or `FileGone`.
  `WorktreeRecoveryError::RestoreForbidden` is gone, because Restore is allowed
  for each status. The error has the new variants `Busy` and `Saturated`
  (D-012).
- A deferred recovery candidate stays listed, so a host can decide it later.
  `WorktreeEditor::recovery_candidates` lists the candidates. One file can have
  several (D-012, D-018).
- `WorktreePresentation` has the surface `recovery_question`. With the default
  and with `standalone()`, kvim asks about recovery records in its own dialog
  and publishes no `WorktreeEvent::RecoveryCandidate`. A host that decides these
  records itself sets `recovery_question(SurfaceOwnership::HostOwned)`.
  `integrated_host()` sets it (D-005, D-012).
- `kvim_input::CommandLineCommand` and `kvim_embed::EditorCommandId` have the
  variant `Recover`, which serves `:rec[over]`. A host that matches either enum
  adds the arm (D-005, D-012).
- `WorktreeEditor::emphasize_source_change`, `source_change_emphasis`,
  `clear_source_change_emphasis`, and `take_source_change_emphasis_result` are gone.
  So are `SourceChangeEmphasis` and its snapshot, outcome, build error, and error types.
  A host calls `WorktreeEditor::report_source_change` with a `SourceChange` after it wrote a file.
  `SourceChange::new` takes the path and a `ChangeSource` label, and `with_ranges` adds the lines.
  `take_source_change_result` replaces the old result call. The incoming highlight replaces the
  emphasis, and `Space gx` or a cursor visit ends it.
  The example `report_source_change.rs` shows the call (D-045).
- `kvim_input::Command` has the commands `YankToLineEnd` and
  `YankSelectionLines`. In the standalone preset `Y` reaches them and no longer
  `YankLine`, and `p` and `P` also work in Visual Block mode. A host that binds
  `Y` for itself changes nothing (D-012).
- `kvim_core::COPIED_TEXT_BYTES_MAX` bounds a register value and a clipboard
  transfer. `kvim_editor` refuses a paste, a delete, a change, or a yank whose
  result would pass it, with `CommandOutcome::Rejected` (D-012, D-022).
- `kvim_language::FORMATTER_DEADLINE` is removed, and an external formatter has
  no deadline (D-012, D-023).
- A `WorktreeEditor` sets no deadline for a file open, a reload, or a save. A
  host that wants to end one calls `WorktreeEditor::stop_waiting` (D-012,
  D-023).
- `:wa`, `:wa!`, `:wqa`, and `:xa` go on after a failed write and report it
  (D-012).
- `WorktreeEditor::take_unconfirmed_writes` returns each save and tree change
  without a confirmed result as a `WorktreeUnconfirmedWrite`. A host calls it
  before it closes the editor, and shows each report after the last wait
  (D-012, D-024).
- `kvim_workspace::MutateRequest` has the fields `named` and `notice`,
  `MutationOutcome` has `replaced`, and `OpenBuffer` has `is_missing`.
  `MutationError` has the variant `SourceChanged`. `FileBuffer` has
  `forget_identity` (D-012).
- `WorktreeEditor::close` and `WorktreeEditor::shutdown` no longer cancel a
  write that the driver accepted and that did not start yet. The write runs, and
  the drain holds it past a deadline (D-012, D-023).
- `WorktreeEvent::ActiveFileChanged`, `FileWritten`,
  `SaveReconciliationRequired`, `RecoveryCandidate`, and
  `WorktreeRecoveryCandidate::path` hold a `kvim_path::FileLocation` instead of a
  `WorktreeRelativePath`. A host with the default file reach receives
  `FileLocation::Contained` alone, so it takes the path with
  `FileLocation::contained` (D-012, D-027).
- `kvim_ui::LineInputError::LineBreak` is removed. `LineInput` draws a line
  break and each other control character in caret notation, so a host deletes
  that match arm (D-007, D-012).
- `EditedLine::insert` changes nothing for a line break. A host passes pasted
  text to `EditedLine::insert_pasted`, which takes the first line (D-007, D-012).
- `WorktreeEditor::recovery_question_awaits_frame` is now
  `question_awaits_frame`, and it reports each open question (D-012).
- No key and no pointer event answers a facade dialog before the host renders it,
  and after an area change until the next render (D-012).
- `WorktreeCapacity::new` lost its `completions` argument. The constants
  `COMPLETION_CAPACITY_MAX`, `WORKER_CAPACITY_MAX`, and `PROCESS_CAPACITY_MAX`
  and the `CapacityError::Completions` variant of the old maxima are gone. Pass
  `(workers, processes)` only. `kvim-path` also lost the `PathComponentsLimit`
  and `CanonicalPathComponentsLimit` variants, because the byte bound always
  refuses first (D-022).
- `kvim_embed::FILE_SIDEBAR_SEARCH_CHARS_MAX`, `WORKSPACE_OPERATION_PATHS_MAX`,
  and `FileSidebarOperationError::QueryTooLong` are gone. A sidebar search query
  and a workspace operation have no size bound (D-022).
- `kvim_embed::EDITOR_COMMAND_COMPLETION_CANDIDATES_MAX` and
  `kvim_tui::COMPLETION_CANDIDATES_MAX` are gone: a completion menu holds every
  candidate and scrolls (D-022). `LineCompletion::open` no longer returns `None`
  for a long list; it returns `None` only when no candidate survives.
- `kvim_ui::SELECTOR_QUERY_CHARS_MAX` and `kvim_workspace::PICKER_QUERY_CHARS_MAX`
  are gone: a query has no size bound. `kvim_fuzzy::FUZZY_TEXT_CHARS_MAX` is
  gone: a match behind the first 512 characters is found.
- `kvim_workspace::PICKER_WALK_DEADLINE`, `PICKER_PREVIEW_DEADLINE`,
  `RIPGREP_DEADLINE`, `RIPGREP_FILE_MATCHES_MAX`, `PREVIEW_BYTES_MAX`, and
  `PREVIEW_LINES_MAX` are gone, and `PickerRequest::deadline` with them. The
  user, a newer request, or `Esc` stops the work (D-023). `PICKER_MATCH_CHARS_MAX`
  and `PREVIEW_LINE_CHARS_MAX` are 65,535, and `RIPGREP_COLUMNS_MAX` follows the
  first (D-022).
- `PreviewKey::new` takes the rows of the preview pane as its fourth argument,
  and `read_preview` takes `(line, rows)` and a `CancellationToken`.
  `kvim_workspace::PickerRequest::run` is unchanged.
- Slice 33 keeps error causes and removes copies:
  - `kvim_lsp::LspError` adds `Json`, which carries the `serde_json` error that
    `MalformedResponse` used to hide. `LspError::Response` adds `message`, and
    `RpcResponseError` adds `message` and `to_error`. `PulledReport`,
    `PublishedDiagnostics`, and `UNCHANGED_REPORT` are public, and
    `kvim_language` reads them from `kvim_lsp`.
  - `kvim_language::DiagnosticsRegistryError::Serialization` adds `category`.
  - `kvim_workspace::write_record` returns `Result<(), UndoFileError>`, and
    `SavedBuffer` adds `undo_warning`. `parse_matches` returns `ParsedMatches`.
    `GitStatus` adds `glyph`, and `kvim_tui::FileRowGit` is an alias of it.
  - `kvim_workspace::GitStatusFailure::Unavailable` carries a `GitUnavailable` cause.
  - `kvim_ui::ListViewport::scroll` and `SidebarState::scroll` take a
    `ScrollDirection` and not a `down` flag.
  - `kvim_core::BufferRevision::from_parts` is gone. Build a revision with
    `BufferRevision::new(BufferGeneration::from_number(..), BufferVersion::from_number(..))`.
  - `kvim_language::FormatterFailure::Unavailable` becomes `Failed(FormatterFault)`, and the
    save report names the fault.
  - `kvim_keymap::PointerModifiers::new` is gone. Start from
    `PointerModifiers::NONE` and call `with_control`, `with_alt`, or
    `with_super_key`.
- Slice 29 removes the language limits that no anchor supported. A consumer that
  named a removed item drops the use:
  - `kvim_syntax`: `HighlightLimits`, `LimitKind`, `Truncation`,
    `Highlighted::truncation`, `HighlightFailure::SourceTooLarge`, the constants
    `SOURCE_BYTES_DEFAULT`, `PARSE_DEPTH_DEFAULT`, `PARSER_WORK_DEFAULT`,
    `CAPTURE_DEPTH_DEFAULT`, `SPANS_DEFAULT`, `SYNTAX_ERRORS_DEFAULT`,
    `BUNDLED_LANGUAGES_MAX`, and `HIGHLIGHT_CACHE_ENTRIES_MAX`.
    `SyntaxHighlighter::highlight` and `highlight_tree` lose their `limits`
    argument. A highlight returns every span and every syntax error, and only
    the cancellation signal stops it.
  - `kvim_lsp`: `LSP_INPUT_BYTES_MAX`, `LSP_OUTPUT_BYTES_MAX`, `LSP_MESSAGES_MAX`, and
    the `LspBound` variants `InputBytes`, `OutputBytes`, and `Messages`.
    `read_frame` takes the reader alone, without a byte budget and a limit.
    `LSP_MESSAGE_BYTES_MAX` is 2,147,483,647, `LSP_REQUESTS_MAX` is
    2,147,483,647 and wraps to 1, and `LSP_HEADER_BYTES_MAX` is 87.
    `ProtocolWriter::settle` ends the pending state of one request identity.
  -  `kvim_lsp` (process and project):
    - `LSP_SHUTDOWN_DEADLINE`, `LSP_FORCED_CLEANUP_DEADLINE`,
      `LSP_PROJECT_CLOSE_DEADLINE`, `LSP_RESULT_ID_BYTES_MAX`,
      `LSP_SERVER_ARGUMENTS_MAX`, `LSP_SERVER_ARGUMENT_BYTES_MAX`,
      `LSP_SERVER_COMMAND_BYTES_MAX`, `LSP_STDERR_BYTES_MAX`,
      `LSP_ENVELOPE_QUEUE_CAPACITY`, `LSP_EVENT_QUEUE_CAPACITY`,
      `LSP_PROJECTS_MAX`, `LSP_SESSIONS_MAX`, `LSP_OPEN_DOCUMENTS_MAX`,
      `LSP_MANAGER_PROCESSES_MAX`, `LSP_MANAGER_DOCUMENTS_MAX`,
      `LSP_MANAGER_QUEUE_CAPACITY_MAX`, `LSP_RELATED_INFORMATION_MAX`,
      `LSP_DIAGNOSTIC_MESSAGE_BYTES_MAX`
    - `LSP_REQUEST_BYTES_MAX`, `LSP_SERVER_LANGUAGES_MAX`,
      `LSP_LANGUAGE_BYTES_MAX`, `LSP_SERVER_SOURCE_BYTES_MAX`,
      `LSP_DIAGNOSTIC_REFRESH_PULLS_MAX`, `ManagerLimits`, `ServerCloseIntent`,
      `ServerCleanupError::ForcedTimeout`, `ServerReport::OutputBound`,
      `DiagnosticsLimits::{related_information, message_bytes, protocol_bytes}`,
      `ProjectDeclaration::{open_documents, queue_capacity}`,
      `ProjectHandle::open_documents`
    - `LspBound::{InputBytes, OutputBytes, Messages, RelatedInformation,
      SourceBytes, DiagnosticMessageBytes, RequestBytes, Languages,
      ResultIdBytes, ServerArguments, ServerArgumentBytes, ServerCommandBytes,
      Sessions, Projects, Processes, QueueCapacity}`
    - `ProjectManager::new` takes no argument.
    - `ServerProcess::close` is async, takes no intent, and returns the
      collecting task after the group received its kill. `shutdown` takes the
      writer alone and waits for no answer. `ServerProcess::open` and
      `ServerSupervisor` take a `ReportSink`, which waits for room, instead of a
      closure that never waits. `LspError::EmptyLanguage` replaces the bound
      error of an empty language. The result queue of a project holds one
      result, and `ProjectHandle::close` reads the results that the driver still
      records.
  -  `kvim_language`:
    - `ANALYSIS_SOURCE_BYTES_MAX`, `ANALYSIS_SOURCE_LINES_MAX`,
      `ANALYSIS_NODES_MAX`, `ANALYSIS_DEPTH_MAX`,
      `ANALYSIS_HIGHLIGHT_SPANS_MAX`, `ANALYSIS_DEADLINE`, `BoundMeasure`,
      `AnalysisError::Bounds`, `LANGUAGE_ADAPTERS_MAX`,
      `RegistryError::TooManyAdapters`
    - `LANGUAGE_PROFILES_MAX`, `LANGUAGE_NAMES_MAX`,
      `LANGUAGE_SELECTOR_BYTES_MAX`, `LANGUAGE_SERVICE_ID_BYTES_MAX`,
      `LANGUAGE_SERVERS_MAX`, `LANGUAGE_ROOT_MARKERS_MAX`, `FORMATTER_ARGS_MAX`,
      `LSP_REQUEST_QUEUE_CAPACITY`, `LSP_CONTENT_CHANGES_MAX`,
      `LSP_FORMAT_EDITS_MAX`, `LSP_PROGRESS_CHARS_MAX`, and the re-exports of
      every removed `kvim_syntax` and `kvim_lsp` item
    - `DiagnosticsRegistryMeasure` loses `Arguments`, `Argument`, and `Command`,
      and `DiagnosticsRegistryError::InvalidValue` also names an empty table.
      `MarkupDocument::highlighted` takes a `CancellationSignal` after the
      highlighter, and `kvim_language` re-exports `CancellationSignal` and
      `NeverCancelled`. `LspError::Saturated` is removed with the request queue
      bound.
  - `kvim_tui`: `LANGUAGE_OUTBOX_MAX` and `HOST_PROGRAMS_MAX`. The language outbox has no
    fixed size, and a host report probes every declared program.
- Slice 34 simplifies the embedding interface:
  - `kvim_tui::FileRowGit` and `kvim_embed::FileSidebarGitState` are gone. Both crates
    re-export `GitStatus`, and `FileSidebarRow::git` returns `Option<GitStatus>`. A host
    renames the type; the variants keep their names.
  - `kvim_ui::Selector::set_candidates` and `kvim_workspace::Picker::set_candidates` take a
    `kvim_ui::CandidateCoverage` in place of the `truncated` flag. A host passes
    `CandidateCoverage::Complete` for `false` and `Truncated` for `true`, or
    `CandidateCoverage::from_truncated(flag)`.
  - `kvim_workspace::identity(&target)` and `kvim_workspace::save(&target, ...)` are the
    methods `FileTarget::identity` and `FileTarget::save`. A caller writes
    `target.identity()` and `target.save(...)` with the remaining arguments.
- The large-file design changes how a consumer reads text (D-046, [`large-files.md`](large-files.md)):
  - `kvim_core`: each read of buffer text returns `TextRead`, a result with the error `NotResident`.
    This covers `line_text`, `line_len_chars`, `line_is_ascii`, `range_text`, `file_content`, and each position conversion.
    `byte_offset` and `source_column` return the coordinate result inside it. `TextBuffer::text` reads the whole text.
    A buffer without pins never fails a read, so a consumer that pins nothing unwraps the result.
    `TextBuffer::pin_lines`, `pin_all`, `is_resident`, and `draft` are new, and `PAGE_BYTES` names the page.
  - `kvim_core`: `BufferBytesMax`, `BufferBytesMaxError`, `BUFFER_BYTES_MAX`, `LoadError`, `EditError::TooLarge`,
    and `TextBuffer::bytes_max` are removed. `TextBuffer::from_text` takes the text alone and returns the buffer.
    The text of a buffer has no byte limit. `COPIED_TEXT_BYTES_MAX` is 20 MiB and two bytes.
  - `kvim_editor`: `EditingState::apply` and each other function that reads text return `TextRead`.
    A host runs a command on copies and drops them on `NotResident`, or it pins nothing.
    `SearchQuery::matches`, `find`, `find_nth`, and `line_matches`, `matching_bracket`, and `TextObject::range` follow.
  - `kvim_language`: `document_position` and `buffer_span` return `TextRead`.
    `buffer_position`, `buffer_range`, `content_changes`, and `FormatEdits::transaction` return their result inside it.
    `SyntaxTree::edited` returns `TextRead`. `FORMATTER_OUTPUT_BYTES_MAX` is 20 MiB.
  - `kvim_settings`: `files.max_file_bytes` is now `files.large_file_bytes`, and `FILE_BYTES_MAX` is now
    `LARGE_FILE_BYTES`. The value is 20 MiB. A host that set the old field sets the new one.
    `files.recovery_max_bytes` and `RECOVERY_BYTES_MAX` are removed, because a recovery record stores changes.
    A host that set the field drops it.
  - `kvim_lsp`: `LSP_DOCUMENT_BYTES_MAX` is 20 MiB.
  - `kvim_embed`: `MemoryEditorError::Text` is removed. `MemoryEditor::open` takes a text of any size.
- Slice 15 of the large-file plan adds `WorktreeRecoveryRefused::BaselineChanged` and
  `kvim_tui::RecoveryRefused::BaselineChanged`. A restore of a large record without its
  file refuses with it. `kvim_workspace::RecoveryBaseline` adds `Large`. A host that
  matches either enum adds the arm (D-046).
- Slice 24 of the large-file plan gives a host the large-file state (D-046, [`large-files.md`](large-files.md#the-facade)):
  - `kvim_embed`: `WorktreeEditor::buffer_text_state`, `request_buffer_text`, and `take_buffer_text` are new.
    Their types are `BufferTextState`, `BufferStorage`, `BufferLoad`, `WholeTextServices`, `BufferTextRange`,
    `BufferTextRequestId`, `BufferTextRefusal`, `BufferText`, and `BufferTextOutcome`. Each enum is exhaustive (D-040).
  - `kvim_embed`: `SourceChangeResult` adds `Reloaded`, for a large file that opened again. A host that matches the enum adds the arm.
  - `kvim_embed`: no open fails for the size of a file. A host that handled a too-large failure drops that branch.
    It reads `buffer_text_state` to learn that a file is large, and reads line ranges in place of the whole text.
  - `kvim_workspace`: `OpenError::TooLarge` is removed. `load`, `load_reporting`, `load_named`, and `load_named_reporting`
    return `LoadRefusal`. `LoadRefusal::Large` names a file above the threshold, and `LoadRefusal::Open` carries the `OpenError`.
  - `kvim_tui`: `SourceReportResult` adds `Reloaded`.

A published enum states which of two kinds it holds, and the attribute follows
from the kind. An enum whose variant demands a decision from a host stays
exhaustive, so a new variant stops the build until the host answers it. An enum
that holds a growing vocabulary carries `#[non_exhaustive]`. A host binds the
members it wants, and ignoring a new member is the correct answer.
`WorktreeEvent` and `Dispatch` are of the first kind. `kvim_input::Command` is
of the second: it names every editor command, a host binds the ones it
publishes, and a new command breaks nothing. `kvim_syntax::SyntaxRole` is of the
second kind for the same reason, so the two carry `#[non_exhaustive]` and are no
exception to reconcile. `kvim_input::PromptEdit` is of the first kind, although
it lives beside `kvim_input::Command`. A host that draws its own prompt line
must answer every edit. A host that absorbed a cursor motion into a wildcard arm
would drop that key with no compile error. The six cursor motions of the prompt
line arrived as such a break. A host adds one match arm for each and moves the
cursor of its own line by characters. Since kvim is before its first release,
that break takes the obligations of this section for one. They are updated
rustdoc and an updated dedicated example, and no version increase and no
migration note. Neither `kvim-tui` nor `kvim-ui` adds a `#[non_exhaustive]`
attribute to a published enum, because every enum of the facade is of the first
kind. A new variant is therefore a breaking change, by design. The compile error
is how a host learns that a new behavior exists. The compile error forces the
host to decide how it handles that behavior. `Dispatch::Interrupted` proves the
rule. It is a new variant, not a flag. Every consumer must handle the new
variant or fail to build. A host that ignored the interruption would run a
command with a stale count, or leave an operator armed. A new variant costs a
host one added match arm. That cost falls due at the version bump that a
breaking facade change already requires. The rejected alternative is
`#[non_exhaustive]`. That attribute would let a host absorb a new variant into a
wildcard arm. A wildcard arm ships the wrong behavior with no compile error to
catch it.

A published enum that names an input also derives `Ord` and `PartialOrd`. A
host can use that value inside its own command vocabulary without building a
parallel type. This rule applies to supported component APIs such as
`PromptEdit`, `ListMotion`, `CompletionCycle`, and `AdaptiveSplit`. An enum that
names an outcome or a fact needs no order.

The rule covers the payload of a variant as well as the variant list. A changed
payload type is a breaking facade change because every host must decide how to
handle the new value. Supported facade payloads must come from supported crates;
private presentation and workspace types must not leak through `kvim-embed`.

Every supported surface in this section carries rustdoc, one owning document,
and the dedicated example of its feature. The supported set includes generic
`kvim-ui` composition, dialog, and sidebar components. It also includes prompt
editing, candidate menus, and editing mode. It includes semantic commands,
worktree status, worktree sidebar publications, host-owned search and page
motion, and the rendered worktree facade. It does not include private `kvim-tui`
adapter payloads or a multi-surface composer adapter for `WorktreeEditor`.
`crates/kvim/tests/repository_policy.rs` proves that last link, so the same rule
governs all of them.

Continuous integration checks minimal features, one representative grammar,
default features, and all valid grammar combinations. Independent external
consumers prove each supported package in isolation. The exact matrix is:

| Crate | Default | Required CI combinations |
|---|---|---|
| `kvim-path` | no optional production features | default |
| `kvim-keymap` | no optional production features | default |
| `kvim-lsp` | no optional production features | default |
| `kvim-language` | editor services with grammar-free service profiles and headless diagnostics | no grammar, `grammar-rust`, `all-grammars` |
| `kvim-ui` | no optional production features | default |
| `kvim-syntax` | no grammar | no grammar, `grammar-rust`, `all-grammars` |
| `kvim-embed` | in-memory editor and worktree source-presentation facade | default, no-default, `worktree`, `grammar-rust`, `all-grammars` |
| `kvim-tui` | internal editor with no grammar | empty partition, default no-grammar editor, no-default + `grammar-rust`, no-default + `all-grammars` |

`kvim-tui` has a valid empty partition under `--no-default-features`. The
required no-grammar editor check uses its default `editor` feature. Each grammar
feature implies `editor`, so the grammar checks disable defaults and select one
grammar feature explicitly.

`kvim-language` forwards the same grammar features without a default grammar.
Its grammar-backed `LanguageRegistry::first_release()` remains valid and empty
without grammar features. Its separate `DiagnosticsRegistry::first_release()`
contains every first-release service profile without grammar features. Path
lookup through the grammar-backed registry remains typed unsupported,
language-name lookup returns none, fenced markup stays plain, and editor
service construction starts no language process. The headless registry can
select and realize diagnostics without enabling syntax or editor code. No lower
or facade layer may assume that Rust or another grammar adapter exists. The
`kvim` binary enables `all-grammars` and `engine-syntect`.
`kvim-language`, `kvim-tui`, and `kvim-embed` forward `engine-syntect`, which is off by default.
Without it no buffer gets the line colors of [`large-files.md`](large-files.md#the-color-engine). Private `test-support` features are not
external combinations. Record an architectural reason before excluding any
future combination.

## Enforced Policy

Continuous integration turns each rule above into a release gate. It runs every
gate on macOS and on Linux.

| Gate | Command | It proves |
|---|---|---|
| Feature examples | `scripts/run-required-examples.sh` | The script reads the authoritative list in [`embedding.md`](embedding.md), then runs every dedicated example. |
| Example policy | `cargo nextest run -p kvim --test repository_policy` | Every public feature module names an example file that exists, no extra example replaces a feature example, and every documented example link resolves. |
| Rustdoc links | `cargo doc --workspace --no-deps --all-features` under `RUSTDOCFLAGS=-D warnings` | Every intra-doc link of the published documentation resolves. |
| Dependency edges | `scripts/check-dependency-edges.sh` | Every direct and transitive kvim edge appears in the layer table above, each isolation charter reaches none of the external crates that it refuses, and every dependency of a supported package is reachable from the same revision or from crates.io. |
| Dependency edge guard | `scripts/test-check-dependency-edges.sh` | The dependency edge gate fails when `cargo tree` fails or answers nothing, when a tree holds a forbidden package, and on an unknown option. |
| Documentation tests | `cargo test --doc --workspace --all-features` | Every runnable doc example compiles and passes. |
| Flake formatting | `nix develop -c nixfmt --check flake.nix` | `flake.nix` holds the standard Nix format. |
| Shell scripts | `nix develop -c bash -c 'shellcheck scripts/*.sh'` | Every repository script passes ShellCheck. |
| Syntax isolation | `cargo check -p kvim-syntax --no-default-features [--features …]` | The syntax package builds with no grammar, with one grammar, and with every grammar. |
| External consumers | `scripts/check-external-consumer.sh` | Independent workspaces compile each supported package through revision-pinned Git dependencies. Facade fixtures cover memory and worktree lifecycles, host-resolved composition, mixed ownership, unified host chrome, host sidebar, and the grammar matrix. Development and minimum supported Rust version toolchains run the same matrix. |

The external-consumer script uses the checked-out repository's `origin` and the
selected Git revision by default. It does not print the repository URL. Pass
`--repository-url` to select a different repository explicitly. Continuous
integration uses `--checked-out-repository`, a `file://` clone of the full-depth
checkout. This preserves outside-workspace, revision-pinned Git behavior and
makes pull-request merge commits available on macOS and Linux without remote
authentication. Run it with `--local-source` to include uncommitted worktree
files without remote authentication. Local mode copies the worktree into a
temporary Git repository because Cargo Git dependencies cannot read uncommitted
files.

Each directory under `fixtures/consumer/` is an independent workspace. Most
fixtures import one supported package. The six `kvim-embed` fixtures may also
import supported companion packages and ratatui. No facade fixture imports
`kvim-tui`, `kvim-runtime`, `kvim-language`, or `kvim-workspace`.

The dependency gate reads the layer table of this document, so the policy and
architecture cannot disagree. A new charter row changes both at once.

## State Ownership

One host event-loop owner owns the visible state of each editor instance. The
standalone terminal loop is one such host. Background work returns typed results
through bounded channels and cannot mutate visible state.

Build a complete candidate before publication. Validate the candidate. Publish
the candidate with one state transition. A failed, cancelled, or obsolete
candidate leaves the previous visible state usable.

[`responsiveness.md`](responsiveness.md) owns the bounds, request identity,
publication gates, latency budgets, and shutdown order for this rule.

### Session Units

The `Session` of `kvim-tui` is a coordinator over units (D-039). A unit is one type that
owns its state and its behavior in its own file. A unit file does not name `Session`.

A unit gets three kinds of input. `Sinks` holds the message line, the log, the reduction
outcome, and the outbox. `Env` holds the read-only host facts. Plain values or one
context struct of at most six fields carry the rest. A unit never takes `&mut Session`.

A unit returns an effect list only when it needs another unit or the coordinator to
change state. The list holds at most four effects. `Session` applies each effect at once,
in order, in the same reduction, before the reduction ends. One applier function serves
each effect type. No effect is stored in a field or queued.

The layout is `session/<unit>.rs` for the unit and `session/glue/<unit>.rs` for the
`impl Session` part. The glue part holds the host entry points, the delegates, and the
applier. A delegate stays only when several callers or a test use its name, or when it
reaches a private applier. A glue file imports named items, never a glob of its unit.

A unit keeps its fields private. Other files reach its state only through its methods,
as the open question of `Confirmations` shows. Each unit call that returns more than one
effect has a unit test of the effect order.

The coordinator keeps the event loop, the key resolution, the command routing,
the edit transaction, and the buffer close. `docs/decisions.md` owns the reasons.

## Dependency Ledger

Each entry records what local code the dependency replaces, where the
dependency may run, and its cost. Record every new dependency here, or in the
more specific owning document, before implementation uses it.

### Every Crate

- `thiserror`
  - Replaces: hand-written error types, `Display` implementations, and manual
    source chains.
  - May run: in every crate that reports a typed failure, including
    `kvim-core`. Only `kvim-settings` needs no error type.
  - Cost: one derive macro at compile time. No runtime cost.

### The Standalone Executable

- `clap`
  - Replaces: the local parser of the command line of the executable.
  - May run: in the `kvim` executable crate only.
  - Cost: one derive macro at compile time and a small parser in the binary.
    Only the `derive`, `error-context`, `help`, `std`, and `usage` features are
    enabled.

### The Imperative Boundary

These dependencies must not run inside `kvim-core`. They stay at the
imperative boundary.

- `crossterm`
  - Replaces: local raw mode, alternate screen, resize handling, enhanced
    keyboard reporting, and key decoding.
  - May run: in `kvim-terminal` only.
  - Cost: compile time and platform-specific transitive code.
- `ratatui`
  - Replaces: a local widget set, cell buffer, and layout implementation.
  - May run: in `kvim-ui`, `kvim-tui`, `kvim-embed`, and the standalone
    composition root. `kvim-embed` renders into a caller-owned cell buffer. The
    standalone root owns the terminal backend and draw call.
  - Cost: compile time. Rendering cost stays bounded by the terminal buffer and
    the visible window content.
- `unicode-width`
  - Replaces: local terminal-cell width tables.
  - May run: in `kvim-ui`, `kvim-tui`, and `kvim-embed`, which lay out cells.
    `kvim-core` defines the terminal-column coordinate type, but it does not
    measure cell width, and `kvim-terminal` normalizes events rather than laying
    out cells.
  - Cost: small. Work stays bounded to visible or otherwise bounded text.
- `futures-util`
  - Replaces: a local polling loop over terminal events, and a local join over
    the shutdown futures of several language servers.
  - May run: in `kvim-terminal`, which owns the event stream, and in `kvim-lsp`,
    which awaits every server of one project together.
  - Cost: one small stream extension API and one bounded join.
- `tokio`
  - Replaces: local thread pools, channels, deadlines, and child-process
    handling.
  - May run: in `kvim-runtime`, `kvim-language`, `kvim-lsp`, `kvim-terminal`,
    `kvim-tui`, `kvim-embed`, and the standalone composition root. Lower public
    drivers return futures and create no runtime. `WorktreeEditor` privately
    owns one runtime and bounded spawners.
  - Cost: compile time, supply-chain size, and a worker thread pool.
- `tokio-util`
  - Replaces: local cancellation flags and shared shutdown state.
  - May run: in `kvim-runtime`, and in crates that own cancellable requests:
    `kvim-language`, `kvim-lsp`, `kvim-tui`, and `kvim-workspace`. A token
    crosses the boundary with its request. `kvim-syntax` names no token. It
    reads one `CancellationSignal` trait instead, so a consumer without an
    asynchronous runtime still cancels a highlight walk.
  - Cost: small. It adds owned cancellation tokens.
- `notify`
  - Replaces: local inotify and FSEvents code for external change hints.
  - May run: behind the portable watch service of `kvim-runtime` only. An
    editor driver reads typed bursts from that service. No host event loop
    touches the platform API.
  - Cost: platform-specific transitive code and one callback thread. Watch
    roots and callback delivery stay bounded.

### Filesystem Confinement

- `cap-std`
  - Replaces: ambient path access and local symbolic-link confinement logic.
  - May run: in `kvim-path` and behind `kvim-workspace` file boundaries. Public
    operations use a capability directory rooted at one canonical worktree.
  - Cost: compile time and descriptor-relative system calls. The security
    benefit is that file access cannot escape its supplied worktree root through
    path traversal or symbolic-link replacement.
- `rustix`
  - Replaces: local system call declarations, which need `unsafe` code.
  -  May run: behind `kvim-workspace` file boundaries. It asks whether the user
    can write a file and which user runs the process. It clears `O_NONBLOCK`
    after an open. On macOS it clones a copied file. In `kvim-lsp` it ends the
    process group of a language server. In `kvim-runtime` it reads the bytes
    that the pipe of an ended command still holds. In `kvim-terminal` it sends
    the stop signals of job control and asks for the session of the process.
  - Cost: no new package. `cap-std` already depends on it.

### Test Dependencies

Both packages are dev-dependencies. No build of an editor holds them.

- `tempfile`
  - Replaces: hand-written temporary directories with predictable names.
  - May run: in the tests of `kvim-path`, `kvim-runtime`, `kvim-language`,
    `kvim-embed`, and `kvim`, and in the doctests of `kvim-embed`.
  - Cost: small. Each directory gets a name that no parallel run shares.
- `rand_chacha`
  - Replaces: a local random number generator in the simulators.
  - May run: in the simulators of `kvim-runtime`, `kvim-language`, and
    `kvim-workspace`. The algorithm is fixed, so one seed replays one run.
  - Cost: small. It adds `rand_core` and `getrandom` to the test build.

### The Text Model

This dependency runs inside `kvim-core`, because the text storage is the text
model. `kvim-core` also uses `thiserror`. Composition resolves user and language indent settings into a
core-owned `IndentPolicy`, so `kvim-core` does not depend on `kvim-settings`.

- `ropey` 1.6
  - Replaces: a local rope or piece table, a local line index, and local
    conversions between byte offsets, character positions, and line indexes.
  - May run: in `kvim-core` only. `kvim-core` keeps the rope private and exposes
    validated coordinates, edit transactions, and owned line text. No other
    crate sees a rope type.
  - Cost: compile time and one chunked tree over the buffer text. Memory stays
    bounded by the maximum file size and by the undo history bound in
    [`text-model.md`](text-model.md).
  - Version reason: the 1.6 line is the stable line, and the Helix editor ships
    on it. It converts between bytes, characters, and lines natively, which the
    five coordinate types need. The 2.0 line is still a beta, so it is not a safe
    base for undo and incremental parsing. The `crop` crate is newer and
    maintained, but it drops character indexing on purpose.
  - Future consideration: move to `ropey` 2.0 after that line reaches a stable
    release. Confirm the character-index API before the move.

### The Line Difference

- `similar` 3.3
  - Replaces: a local Myers difference over the lines of two texts.
  - May run: in `kvim-core` only, inside the pure functions that
    [`changes.md`](changes.md) names. A worker calls them, never the event loop.
  - Cost: compile time of one crate without a required dependency. The license is
    Apache-2.0. Only the features that the line difference needs are enabled, and
    no optional dependency.
  - Review (D-011): release 3.3.0 is older than 14 days, holds no advisory, and
    needs Rust 1.85. Its deadline option stays unused (D-023).
  - Alternatives considered: `imara-diff` 0.2 needs `hashbrown` 0.15 beside the
    present 0.17, and the policy permits no such duplicate.

### Grapheme Clusters

This dependency runs inside `kvim-editor`, because the cursor rule of
[`text-model.md`](text-model.md) needs a segmentation table that `kvim-core`
does not hold.

- `unicode-segmentation` 1.12
  - Replaces: a local Unicode grapheme cluster break table and the boundary
    walk over it.
  - May run: in `kvim-editor` only, over one line at a time. `kvim-core` reports
    whether a line holds ASCII characters alone, and an ASCII line needs no
    segmentation, so the walk runs on other text alone.
  - Cost: compile time and the break table. One walk reads one line, which the
    file settings bound, so a step and a delete stay bounded.
  - Version reason: the 1.x line implements the current Unicode text
    segmentation annex and carries no further dependency.

### Case Mapping

This dependency runs inside `kvim-editor`, because the case commands change text
and `kvim-core` holds no case table.

- `icu_casemap` 2.3
  - Replaces: a local Unicode case mapping table and the rules of special
    cases, for example the sharp s and the final sigma.
  - May run: in `kvim-editor` only, over the text of one case command.
  - Cost: compile time and the embedded case data of `icu_casemap_data`, which
    its default features add to the binary.

### The Worker Service

These dependencies run only on the bounded worker service.

- `tree-sitter`
  - Replaces: a local Rust parser and incremental reparse logic.
  -  May run: in `kvim-syntax`, when a direct consumer or editor driver submits
    synchronous highlight work through its bounded worker spawner. May also run
    in the analysis module of `kvim-language`, which owns the parse that the
    indent query and the next incremental reparse also read.
  - Cost: compile time, native code, and bounded parse memory for each buffer.
- `tree-sitter-highlight`
  - Replaces: nothing in the product. It is the reference of the span walk in the
    tests of `kvim-syntax` (D-033).
  - May run: in the tests of `kvim-syntax` only. It is a development dependency.
  - Cost: none for a consumer.
- `tree-sitter-rust`
  - Replaces: a local Rust grammar and local highlight queries.
  - May run: in `kvim-syntax` when its Cargo grammar feature is enabled.
  - Cost: generated C code and compile time.
-  The other 23 grammar crates:
  - `tree-sitter-asm`, `tree-sitter-bash`, `tree-sitter-c`, `tree-sitter-cpp`,
    `tree-sitter-css`, `tree-sitter-fish`, `tree-sitter-glsl`, `tree-sitter-go`,
    `tree-sitter-hcl`
  - `tree-sitter-html`, `tree-sitter-javascript`, `tree-sitter-json`,
    `tree-sitter-lua`, `tree-sitter-md`, `tree-sitter-nix`,
    `tree-sitter-python`, `tree-sitter-scss`, `tree-sitter-sequel`,
    `tree-sitter-toml-ng`, `tree-sitter-typescript`, `tree-sitter-xml`,
    `tree-sitter-yaml`, and `tree-sitter-zig`
  - Replaces: a local grammar and local highlight queries for each registered
    language. [`language-services.md`](language-services.md) owns the language
    table.
  - May run: in `kvim-syntax` when its Cargo grammar feature is enabled. Each
    crate is catalog data. No crate name reaches code above that boundary.
  -  Cost: generated C code and compile time for each grammar. Standalone kvim
    enables every grammar, so a user installs no parser file. One host and one
    toolchain measured the whole set. The release executable grew from 5,402,048
    bytes to 19,872,288 bytes. The cold release build grew from 22.2 s to 29.5
    s. The user accepted that cost, so the complete language table works in the
    standalone build. Public consumers enable only the grammar features that
    they use.
  -  Version reason: every one of these crates carries its parser through
    `tree-sitter-language`, not through the `tree-sitter` runtime. So all of
    them link against the single pinned `tree-sitter` version. `tree-sitter-md`
    keeps its `tree-sitter` dependency behind an optional feature that kvim
    leaves off, which is what keeps a second runtime version out of the build.
    `tree-sitter-toml-ng` replaces the unmaintained `tree-sitter-toml` crate,
    which still requires the 0.20 runtime line.
  - Irregular shapes: `tree-sitter-fish` and `tree-sitter-scss` supply the older
    `language()` accessor instead of a `LANGUAGE` constant.
    `tree-sitter-typescript` and `tree-sitter-xml` each hold more than one
    grammar. `tree-sitter-hcl` ships no highlight query, so
    [`language-services.md`](language-services.md) records the vendored query
    and its license.

- `syntect` 5.3
  - Replaces: a local line-based regex highlighter for large files.
  - May run: in `kvim-syntax` behind its feature `engine-syntect`, which is off
    by default, on the bounded worker of the consumer.
    [`large-files.md`](large-files.md#the-color-engine-crate) owns the rule.
  - Cost: compile time, a packed syntax set of 75 syntaxes in the binary, and
    10 further crates. Only the `parsing`, `default-syntaxes`, and `regex-fancy`
    features are enabled, so no C code, no theme, and no loader enter.
  - License: the crate is MIT. The syntax files come from the Sublime Text
    packages, whose own permissive license text is no SPDX license and which
    `cargo deny` does not see. The user accepted that text (D-046).
  - Review (D-011): release 5.3.0 is older than 14 days. It needs `bincode`
    1.3.3, which has the unmaintained advisory RUSTSEC-2025-0141, so
    `deny.toml` names one exception. The exception ends with the first
    `syntect` release without `bincode`. The crate decodes only the data that
    it ships.

### The Language-Server Task

These dependencies run only in the bounded language-server task.

- `serde`
  - Replaces: hand-written JSON-RPC envelope parsing.
  - May run: in bounded language-server tasks inside `kvim-lsp`, and in
    `kvim-language`, which builds the initialization data and reads the answers
    that its adapters declare.
  - Cost: derive macros and compile time.
- `serde_json`
  - Replaces: a local JSON parser and serializer.
  - May run: in bounded language-server tasks inside `kvim-lsp`, and in
    `kvim-language`, for the same declarations and answers.
  - Cost: compile time. Allocation stays inside the bounded task.

### The Markup Of One Answer

- `pulldown-cmark` 0.13, with no default feature
  -  Replaces: a local CommonMark reader. A local reader would have to answer
    the edge cases of the grammar itself. They are an emphasis run, a link
    reference, a lazy continuation line, a list item that continues, and a fence
    that never closes.
  -  May run: in the markup module of `kvim-language` only. No type of the crate
    leaves that module, so the dependency stays at one boundary. The parse is
    pure. The parse of one hover answer runs off the terminal event loop. The code of a fence takes the
    Tree-sitter highlight of its language. Only a crate below `kvim-tui` may
    hold a grammar and select by a language name. The document is complete when
    it leaves `kvim-language`, and `kvim-tui` paints it. See
    [`language-services.md`](language-services.md).
  - Cost: compile time, and one further crate in the build, `unicase`. Every
    other dependency of the crate already stands in the lock file. One parse
    costs one pass over the answer, and the protocol message bounds that text.
  - Version reason: the 0.13 line is the current release line of the crate. The
    default features carry an HTML renderer and an option parser, and the
    module walks the event stream instead, so both stay off.

## Release Profile

The Cargo release profile keeps `panic = "unwind"`. Terminal restoration must
not depend on unwinding.

A panic hook is the primary restoration path on every platform. The terminal
session installs the hook when it enters the terminal and removes it after a
successful restore. So the hook exists exactly while the terminal holds the
setup steps. The hook restores the cursor shape and keyboard reporting first. It
then disables bracketed paste and mouse capture. It shows the cursor before it
leaves the alternate screen, and it disables raw mode last. It then calls the
hook that it replaced, so the normal panic message still reaches the user. The
hook writes the terminal steps and records one report. It allocates nothing and
locks no editor state, because a panic can leave both unusable. It ignores every
write failure, because no report path remains.

The setup order is the exact reverse of the restore order. A terminal with the
kitty keyboard protocol keeps one flag stack for each screen. So the push of the
keyboard flags follows the entry into the alternate screen, and the pop precedes
the leave. The terminal is asked once whether it holds that stack. A later setup
runs beside the event stream, which reads the same input, so it reuses the
answer.

The hook runs for a panic of each thread, and it cannot know whether the process
survives. The runtime catches a panic of a worker where unwinding works, and the
editor continues. The hook therefore restores the terminal in each case and
reports the restore to the event loop. A loop that still runs applies the setup
steps again and draws a complete frame (D-032). The panic message stays on the
normal screen, and the failed request reports its failure as before.

`Drop` is the secondary path. It restores the same steps where unwinding works.
Correctness never depends on it.

The measured reason: on macOS 26.5.1 a panic cannot unwind. The process prints
the panic message, reports `fatal runtime error: failed to initiate panic, error
5`, and aborts, so no destructor runs. A standalone measurement confirmed both
halves: a `Drop` guard did not run, and a hook of `std::panic::set_hook` did run
before the abort.

The behavior belongs to the operating system, not to one toolchain. The same
measurement aborts identically on the nixpkgs Rust 1.97.1 toolchain and on the
nixpkgs Rust 1.95.0 toolchain. It also aborts on the official upstream 1.97.1
toolchain from fenix. No toolchain pin avoids it.

The `KVIM_PANIC_PROBE` environment variable makes the running executable panic
after its first frame. It verifies the restoration path in a pseudo-terminal.
Any value enables it. The composition root reads whether the variable exists,
and it never reads and never reports the value. The variable is a diagnostic,
not an editor feature.

The profile uses portable settings only. It does not use target-specific or
unsafe optimization flags.

## Nix And Packaging

The Nix flake pins `nixpkgs` through `flake.lock`. Development, package, check,
and application outputs support Linux and Darwin systems.

The `rust-toolchain.toml` file at the repository root names the exact Rust
version. It is the single source of truth for that version. The flake reads it
through the `rust-overlay` input, so the toolchain never drifts with `nixpkgs`.
The `legacyPackages` attribute set carries no overlay, so every output imports
`nixpkgs` with the overlay applied instead.

The development shell supplies Cargo, Rust, rustfmt, Clippy, and
`rust-analyzer` from that one pinned toolchain. It also supplies nixfmt, `git`,
and ripgrep from `nixpkgs`, and the build tools mbx, cargo-nextest, and on Linux
clang with mold (D-035). The `ci` shell is the same without the language tools.
The `msrv` and `supply-chain` shells carry no mbx.

The package output builds with the pinned toolchain too. It builds a Rust
platform from the toolchain with `makeRustPlatform`, because the
`rustPlatform` attribute set of `nixpkgs` builds with the Rust of `nixpkgs`.

Continuous integration runs every Rust command except the minimum supported
version checks through `nix develop .#ci`. So it uses the pinned toolchain, mbx,
and cargo-nextest of the flake. The minimum supported version jobs use the
`msrv` shell, which reads `Cargo.toml`, not the pinned development version.
Continuous integration caches the Nix store and the mbx and Cargo entries; only
pushes to the default branch save them (D-036).

The package output builds the `kvim` executable from `Cargo.lock`. The package
version comes from `Cargo.toml`. Package metadata declares the MIT license.

kvim calls external commands for the read-only Git status, ripgrep search, the
language servers, the external formatters, and the system clipboard. The package
output wraps the executable and supplies `git`, ripgrep, and `rust-analyzer`.
The wrapper takes `rust-analyzer` from the pinned toolchain, so the server
version matches the compiler that the flake pins. It takes that one program from
the toolchain, and no other program of it. The complete toolchain would put its
Cargo and its Rust in front of the commands that the user chose for the edited
project. The wrapper supplies no other language server and no formatter. The
registry declares 22 server programs and 12 formatter programs. One workspace
uses few of them, so each of those programs comes from the host `PATH`. The
package check also needs `git` inside the build sandbox, because the Git status
tests run one real repository. The clipboard command comes from the host
platform, because it differs between macOS and each Linux display server. A
direct Cargo installation requires all of these commands on the caller's `PATH`.
Still, kvim reports a missing command as a typed unavailable state and stays
usable.

Continuous integration verifies macOS and Linux together. Windows verification
stays outside the first release.

## Host Report

kvim answers one question about the host: does this machine hold the programs
that the editor runs? Two entry points ask it, and one builder answers both.
`kvim --diagnostics` prints the report and exits, before the editor starts.
`:diagnostics` opens the same report in a buffer, while a user edits. One
builder serves both, so the flag and the command can never disagree about what
the host holds.

The report names the version of the executable. It names the resolved workspace
root and whether the language services attach to it. It names the search command
of the picker and the Git command of the file tree. It names every
language-server program and every formatter program of the registry. It names
the clipboard commands of this host and the resource limits. One program row
names the program, whether the search path holds it, and the languages that
declare it. Each heading of a program section counts the declared, the found,
and the missing programs of that section. So a reader finds an incomplete host
in one line. The report carries no escape sequence, so a redirected output and
an editor buffer both stay readable.

`crates/kvim-tui/src/diagnostics.rs` owns the internal report builder because it
also serves the `:diagnostics` buffer. `kvim-embed` wraps that builder with
`WorktreeHostReportRequest` and `WorktreeHostWorkspace`.
`WorktreeHostReportRequest::built_in` selects the built-in language registry
without exposing its implementation type. The standalone binary uses those
facade-owned types and has no direct `kvim-tui` or `kvim-language` dependency.

The probe reads the executable search path once for each distinct program,
and the picker and the file tree add one program each. The declared tables have
no count bound (D-022). This build declares 22 server programs and 12 formatter
programs.

A search-path lookup is filesystem work, so the terminal event loop must never
run it. `kvim --diagnostics` runs before that loop exists and probes directly.
`:diagnostics` submits one bounded worker job instead. The message line reports
that the probe runs, the editor stays fully usable, and the buffer opens when
the job answers. A second `:diagnostics` starts no second probe while one runs.
A cancelled, saturated, timed out, or failed probe opens no buffer and reports
the outcome on the message line. The user asked for the report and must learn
that it failed. See [`responsiveness.md`](responsiveness.md).

## Binding Documents

- [`decisions.md`](decisions.md) owns every decision of the project, each with its
  date, alternatives, and consequences.
- [`neovim-parity.md`](neovim-parity.md) owns the behavior choices that follow from
  Neovim and the user's configuration.
- [`text-model.md`](text-model.md) owns text coordinates, edit transactions,
  undo, encoding, size limits, and the indent policy.
- [`input-actions.md`](input-actions.md) owns editor modes, semantic commands,
  shared key dispatch, input snapshots, and the standalone bindings.
- [`responsiveness.md`](responsiveness.md) owns background work, bounds,
  publication gates, latency budgets, and shutdown.
- [`windows.md`](windows.md) owns the window tree, layout, focus, resize,
  generic sidebars and their tree mechanics, the domain-neutral selector,
  rendering, the standalone theme, and the editor log.
- [`files.md`](files.md) owns buffers, saving, external-change conflicts,
  confined worktree paths, persistent undo files, workspace mutations, and
  picker limits.
- [`language-services.md`](language-services.md) owns the language adapter
  boundary, independent syntax, project-scoped LSP, position encoding, and the
  formatter.
- [`git.md`](git.md) owns read-only Git status reads, recorded entry states, and
  safe Git execution.
- [`clipboard.md`](clipboard.md) owns the system clipboard boundary, the
  register shape rule, and the platform commands.
- [`settings.md`](settings.md) owns the `EditorSettings` structure and every
  default value.
- [`reviewgraph-integration.md`](reviewgraph-integration.md) owns the deferred
  ReviewGraph relationship and source attribution.
- [`embedding.md`](embedding.md) owns host, facade lifecycle, facade outcomes,
  and public examples. `kvim-embed` owns the supported high-level contract.
  `kvim-tui` owns only its hidden non-contract implementation seam.
