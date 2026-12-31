# Limit decisions for slices 27, 28 and 29 (D-022), from the code of 2026-12-27

Status: Decided by Fable on 2026-12-30 (read-only pass; code state of 2026-12-27 to 2026-12-30). Binding input for plan 001 slices 27, 28, and 29 (D-022). The implementer verifies each row marked **verify** and checks each constant against the current code first.

I read the present values and doc comments of every constant in `crates/`. I did not read most of the code paths that enforce them, and I built and ran nothing. Rows marked **verify** rest on a property the implementer must confirm first.

Anchor codes:

| Code | Fact |
|---|---|
| NV | Neovim (D-007). `:help limits`: text, line and buffer counts end at 2^31-1; undo and registers are bounded by memory only; a mapping holds 50 keys. Defaults: `undolevels` 1000, `mousetime` 500, `mousescroll` ver:3, jumplist 100, `messagesopt` history:500, count clamps to 999,999,999, typeahead 16,380 bytes, 588 swap names. Clipboard: notice at 1 s, stop at 10 s. LSP: no request deadline, `exit_timeout=false`, debounce 150 ms. `Ctrl-C` interrupts. `E36` refuses a split without room. |
| OS | `PATH_MAX` 4096 and `NAME_MAX` 255 (Linux; macOS refuses earlier itself). `MAXSYMLINKS` 40. `winsize` columns and rows are `u16`. inotify watch limit, `ARG_MAX`, `RLIMIT_NOFILE`. `available_parallelism()`. |
| LSP | The protocol `integer` ends at 2^31-1. It defines two header fields, no message maximum and no deadline. |
| CFG | Defaults of the user's plugins: which-key delay 200 ms, nvim-tree width 30 and watcher debounce 50 ms, Telescope and `rg` without caps. |
| ST | Structure: an owner, a type, or another bound already covers it. |

Already gone from the code (no work left): `CLIPBOARD_BYTES_MAX`, `SEARCH_MATCHES_MAX`, `SEARCH_SCAN_BYTES_MAX`, `UNMAPPED_EVENT_SKIP_MAX`, `SHUTDOWN_DEADLINE` (kvim), every `DIFF_*` and `REVIEW_*` constant, `LSP_PENDING_REQUESTS_MAX`, `LSP_LOCATIONS_MAX`, `LSP_HOVER_BYTES_MAX`, `LSP_CONFIGURATION_ITEMS_MAX`, `LSP_REQUEST_DEADLINE`, `LSP_FORMAT_DEADLINE`, `LSP_DIAGNOSTIC_DEADLINE`, `LSP_DIAGNOSTICS_MAX`, `LSP_MERGED_DIAGNOSTICS_MAX`, `LSP_RESTARTS_MAX`, `LSP_INITIALIZE_DEADLINE`, `FORMATTER_DEADLINE`, `WHICH_KEY_BODY_SHARE`. Already correct: `LSP_DIAGNOSTIC_PULL_DELAY` 150 ms, `EDITOR_COMMAND_DESCRIPTORS_MAX` (table length), `REGISTER_BYTES_MAX` (= `COPIED_TEXT_BYTES_MAX`).

## Slice 27

### Group B: editing, registers, search

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `TRANSACTION_CHANGES_MAX` (core/transaction.rs) | 4,096 | Remove (TXT-12) | ST: changes are disjoint ranges of one buffer, so the text bound covers the count | None; an edit that fails names its cause | `BUFFER_BYTES_MAX` |
| `INDENT_COLUMNS_MAX` (core/indent.rs) | 256 | Remove; today `>>` stops silently at 256 | ST: an indent is part of a line | The buffer-size refusal with a message | `BUFFER_BYTES_MAX` |
| `REGISTER_BYTES_MAX`, `COPIED_TEXT_BYTES_MAX` (editor/register.rs, core/buffer.rs) | buffer + 2 | Keep, derived | ST: one text and one CRLF | Typed refusal with a message | `BUFFER_BYTES_MAX` |
| `NAMED_REGISTERS_MAX` (editor/register.rs) | 36 | Keep | ST: 26 letters and 10 digits | Cannot be reached | none |
| `SEARCH_QUERY_CHARS_MAX` (editor/search.rs) | 256 | Remove | NV; the query is prompt text or a word of the buffer | None | prompt rows of group C |
| `INSERT_TEXT_BYTES_MAX` (editor/state.rs) | 64 KiB | Remove | NV; the buffer bound refuses | Buffer-size message | `BUFFER_BYTES_MAX` |
| `TEXT_OBJECT_SCAN_CHARS_MAX` (editor/text_object.rs) | 1 MiB | Remove; the scan stops at the buffer ends | ST | "No object", as today | Gate G-1: needs a new design before the file bound rises |
| `MOTION_COUNT_MAX` (editor/state.rs) | = `COUNT_MAX` | Keep, derived | ST | See `COUNT_MAX` | `COUNT_MAX` |
| `PASTE_BYTES_MAX` (keymap/resolver.rs) | 65,536 | Remove, after the held-paste sum below exists | NV; the target (buffer or prompt) bounds the text | Buffer-size message; no paste disappears | held-paste sum |

### Group C: keys, commands, settings

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `HELD_INPUTS_MAX` (tui/session/held_input.rs) | 4,096 | 16,380 | NV typeahead (4 × 0xfff); one input is at least one byte, so kvim never holds less than Neovim. The present reason (Linux tty buffer) is 1,024 on macOS | The approved D-017 message; `Ctrl-C` is never held | D-017 amendment |
| Held paste bytes (no constant) | unbounded | New checked sum ≤ `file_bytes_max` of the settings | ST: more text than one buffer holds can never land | Same message; the text stays in the clipboard | `PASTE_BYTES_MAX` removal |
| `COUNT_MAX` (settings) | 9,999 | 999,999,999, clamp and no drop | NV | The command runs with the clamped count | Preconditions below |
| `SEQUENCE_KEYS_MAX` (keymap/sequence.rs) | 8 | 50 | NV mapping length | Typed error for the binding | `PENDING_KEYS_MAX` |
| `PENDING_KEYS_MAX` (settings) | 4 | 50 | ST: equal to the row above; settings cannot import keymap, so a const assert in `kvim-input` | As above | `SEQUENCE_KEYS_MAX` |
| `COMMAND_LINE_CHARS_MAX` (input), `LINE_INPUT_TEXT_CHARS_MAX`, `LINE_INPUT_PREFIX_CHARS_MAX` (ui/line_input.rs) | 1,024 / 4,096 / 64 | Remove | NV: memory only. **Verify** the field draws only its visible part | None; the field clips at its width | none |
| `BINDINGS_MAX`, `BINDING_MANIFEST_ENTRIES_MAX`, `BINDING_OVERRIDES_MAX`, `BINDING_REPLACEMENTS_MAX`, `WORKTREE_HOST_BINDINGS_MAX`, `WORKTREE_BINDING_OVERRIDES_MAX` | 4,096 … 64 | Remove | NV: no mapping count limit; a declared table is as long as its source | None | each other |
| `SCOPES_MAX` (keymap), `WORKTREE_HOST_SCOPES_MAX` (embed) | 32 / 16 | Remove. **Verify** no `u32` bit mask indexes scopes; if one does, keep the mask width as a compile-time check | ST: the scope type states its count | None, or a compile error | the const assert in composition.rs |
| `COMMAND_ID_BYTES_MAX`, `COMMAND_LABEL_BYTES_MAX`, `WORKTREE_OWNER_LABEL_BYTES_MAX`, `WORKTREE_GROUP_LABEL_BYTES_MAX` | 64 / 96 / 32 / 32 | Remove | ST: the overlay clips at its column | Clipped with a mark | none |
| `KEY_LABEL_BYTES_MAX` (keymap/key.rs) | 11 | Keep | ST: computed from the longest label | Cannot be reached | none |
| `POINTER_EVENTS_COALESCE_MAX` (keymap/pointer.rs) | 32 | Remove the check | ST: ticks are a `u8`; the scroll stops at the buffer end | None | none |
| `MOUSE_DOUBLE_CLICK_INTERVAL_DEFAULT`, `MOUSE_SCROLL_ROWS_DEFAULT` (settings) | 500 ms / 3 | Keep | NV | None | none |
| `MOUSE_DOUBLE_CLICK_INTERVAL_MAX`, `MOUSE_SCROLL_ROWS_MAX` (settings) | 2 s / 100 | Remove | NV accepts each value | None | none |
| `WHICH_KEY_DELAY_DEFAULT`, `FILE_TREE_WIDTH_CELLS_DEFAULT` (settings) | 500 ms / 40 | 200 ms / 30 | CFG; not limits. The plan requires a capture for the user before the commit | None | docs/input-actions.md, docs/windows.md |
| `NOTIFICATION_ROWS_MAX`, `NOTIFICATION_SPINNER_PERIOD_DEFAULT`, `NOTIFICATION_DONE_TTL_DEFAULT` (settings) | 16 / 1 s / 2 s | Keep; kvim design (values from fidget.nvim) | none | Older rows hide; the log keeps each | none |
| `WAITING_WRITES_MAX` (tui/session.rs) | 2 | Keep | ST | The present refusal | none |
| `tab_width`, `scrolloff`, split ratio, resize step (settings) | 4, 2/4, 2.5, 6 | Keep; `tab_width` range 1 to 9,999 | NV, CFG | Settings error | none |

Preconditions for `COUNT_MAX` (its own commit, last in slice 27):
- A repeated insert or put calculates `len × count` against the buffer bound before any work, so `999999999ix` refuses at once.
- A counted motion or operator stops at the first step that changes nothing.
- A counted `n` reduces the count by the cycle length once a step returns to its start.
- A consumer that fits none of these rules runs in steps that `Ctrl-C` can end (NV).

## Slice 28

### Group D: background work and processes

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `PROCESS_DEADLINE_DEFAULT`, `WORKER_DEADLINE_DEFAULT` (runtime/lib.rs) | 10 s / 5 s | Remove; the default is no deadline | D-023, NV. Owners: newer request, `Ctrl-C`, exit. **Verify** each of the three driver call sites has an owner and the 1 s notice | Wait notice; `Ctrl-C` | `WAIT_NOTICE_DELAY` |
| `READ_DEADLINE` (clipboard/system.rs) | 10 s | Keep | NV, D-023 | The paste ends with a message; held keys run | none |
| `WAIT_NOTICE_DELAY` (tui/session/waiting.rs) | 1 s | Keep; add the anchor to the comment | NV clipboard notice | — | none |
| `WORKER_CONCURRENCY_LIMIT_MAX`, `PROCESS_CONCURRENCY_LIMIT` (runtime/lib.rs) | 8 / 8 | Remove the constant 8; both follow `available_parallelism()` | OS: the system reports the value; the rule is equal on each machine | Work waits; wait notice | Tokio blocking threads ≥ worker permits; `RECOVERY_WORKERS_MAX` follows |
| `EVENT_QUEUE_CAPACITY`, `EVENT_QUEUE_CAPACITY_MAX` (runtime/lib.rs) | 256 / 4,096 | Remove; the result queue has no fixed size | ST: the event loop alone admits work, and each owner (buffer, picker, tree, clipboard) holds one running and one newest waiting request. Precedent: slice 17a | Nothing is dropped | embed `COMPLETION_CAPACITY_MAX`, `WORKER_CAPACITY_MAX`, `PROCESS_CAPACITY_MAX` go (D-012 note) |
| `PROCESS_INPUT_BYTES_MAX` (runtime/lib.rs) | 8 MiB | Remove | ST: the caller already holds the bytes | None | the assert in clipboard/system.rs goes |
| `PROCESS_OUTPUT_BYTES_DEFAULT`, `PROCESS_OUTPUT_BYTES_MAX` (runtime/lib.rs) | 1 MiB / 16 MiB | Remove both. Each request names a bound for each stream: a text bound, or "unbounded" with the structure in a comment | ST | Typed error that names the size | clipboard read = `COPIED_TEXT_BYTES_MAX`; formatter and Git rows |
| `EVENT_ERRORS_MAX` (kvim/editor.rs) | 8 | Remove; the error kind decides: an interrupted read repeats, each other error ends kvim | ST | kvim ends with the error text; recovery records stay | none |
| `RECOVERY_PROCESS_CAPACITY`, `PICKER_DISPATCH_MAX`, `WORKSPACE_DISPATCH_MAX`, `DISPATCH_PASSES_MAX` (tui/driver.rs) | 1 / 2 / 1 / 2 | Keep | ST: slot counts of the transition model | — | none |
| Tokio runtimes (kvim/main.rs, embed/executor.rs) | library defaults (512 blocking threads) | State `max_blocking_threads` in code, derived from the worker permits | ST | Work waits | worker permits |

### Group E: file watcher

Design: kvim keeps watching the complete workspace. I chose this over the earlier proposal (expanded directories only), because follow mode needs every change. The operating system's watch limit is the bound.

| Constant (runtime/watch.rs) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `WATCH_COALESCE_WINDOW` | 200 ms | 50 ms | CFG | None | none |
| `WATCH_DIRECTORIES_MAX`, `WATCH_DIRECTORY_SCAN_MAX` | 4,096 / 4,096 | Remove | OS: the system refuses a watch | The present report that names the system setting | none |
| `WATCH_DEPTH_MAX` | 16 | Remove | ST: the path bound ends the walk. **Verify** the walk enters no linked directory | Path refusal | `WORKTREE_PATH_COMPONENTS_MAX` |
| `WATCH_EVENT_QUEUE_MAX` | 1,024 | Remove; the callback marks the directory in a set, with one "lost" flag | ST: one mark for each watched directory | A lost-event report starts a rescan, as today | none |
| `WATCH_BATCH_QUEUE_MAX` | 16 | 1; a new burst merges into the waiting burst | ST | None | none |
| `WATCH_BATCH_DIRECTORIES_MAX`, `WATCH_BURST_EVENTS_MAX` | 64 / 4,096 | Remove | ST: a burst names watched directories; the window ends it | None | none |

### Group F: tree, pickers, search, preview

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `PICKER_WALK_DEADLINE`, `PICKER_PREVIEW_DEADLINE`, `RIPGREP_DEADLINE` (workspace) | 5 s / 2 s / 5 s | Remove | D-023: a new key, a new selection, or `Esc` stops the work | Partial list with a progress mark | none |
| `WALK_DIRECTORIES_MAX` (walk.rs) | 4,096 | Remove | CFG; a worker walks, and a newer walk or `Esc` stops it | The truncation mark goes away | none |
| `WALK_DEPTH_MAX`, `TREE_DEPTH_MAX` | 16 / 16 | Remove. **Verify** neither walk enters a linked directory | ST: `WorktreeRelativePath` refuses a deeper path | Path refusal | `WORKTREE_PATH_COMPONENTS_MAX` |
| `IGNORE_FILE_BYTES_MAX` (walk.rs) | 64 KiB | = the file bound | ST: an ignore file is one text | A message names the ignore file | `FILE_BYTES_MAX` (temporary) |
| `IGNORE_PATTERNS_MAX` (walk.rs) | 512 | Remove | ST: at most one pattern for each line | None | none |
| `TREE_DIRECTORY_ENTRIES_MAX`, `TREE_DIRECTORY_SCAN_MAX`, `TREE_ENTRIES_MAX` (tree.rs) | 512 / 4,096 / 8,192 | Remove | CFG: nvim-tree has no cap; a worker reads, and a collapse stops the read | None. Check the cost on the large repository of the slice | sidebar row rows of group K |
| `TREE_PENDING_READS_MAX` | 64 | Remove; one pending flag for each expanded directory | ST | No read is dropped | none |
| `TREE_SEARCH_READS_MAX`, `TREE_SEARCH_MATCHES_MAX` | 64 / 256 | Remove; the search reads one listing at a time until a new query or `Esc` | ST | Progress mark | none |
| `TREE_SEARCH_CHARS_MAX`, `PICKER_QUERY_CHARS_MAX`, `SELECTOR_QUERY_CHARS_MAX`, embed `FILE_SIDEBAR_SEARCH_CHARS_MAX` | 64 / 128 / 128 | Remove | NV: prompt text | None | each other |
| `FUZZY_TEXT_CHARS_MAX` (fuzzy) | 512 | Remove; today a match behind 512 characters is silently missed | ST: a candidate is a path (OS) or one clipped line | None | `PICKER_MATCH_CHARS_MAX` |
| `PICKER_MATCH_CHARS_MAX`, `PREVIEW_LINE_CHARS_MAX` | 160 / 400 | 65,535 | OS: the widest row a terminal reports | Clipped with a mark | `RIPGREP_COLUMNS_MAX` |
| `RIPGREP_COLUMNS_MAX` (ripgrep.rs) | 160 | = `PICKER_MATCH_CHARS_MAX`, and add `--max-columns-preview`; today `rg` omits a long line completely | OS | Clipped row | row above |
| `RIPGREP_FILE_MATCHES_MAX` | 32 | Remove (`--max-count` goes) | CFG; the total bound covers it | The "more matches" mark | `RIPGREP_MATCHES_MAX` |
| `PREVIEW_LINES_MAX` | 200 | The rows of the preview pane, sent with the request | ST | None | none |
| `PREVIEW_BYTES_MAX` | 128 KiB | Remove; the worker reads line by line to the target and clips each line | ST; a newer selection stops it | None | `PREVIEW_LINE_CHARS_MAX` |
| `PREVIEW_CONTEXT_LINES`, `SEARCH_CHARS_MIN` | 8 / 1 | Keep; layout values, not limits | — | — | none |
| `COMPLETION_CANDIDATES_MAX` (tui/completion.rs), `EDITOR_COMMAND_COMPLETION_CANDIDATES_MAX` (embed) | 64 / 64 | Remove; today a longer list gives no menu | NV: lists each match; the menu scrolls | None | each other |
| `RIPGREP_MATCHES_MAX`, `RIPGREP_OUTPUT_BYTES_MAX`, `PICKER_CANDIDATES_MAX`, `SELECTOR_CANDIDATES_MAX`, `WALK_FILES_MAX` | 1,024 / 1 MiB / 4,096 | Temporary; see the list below | — | "First part" mark (slice 21) | each other |

### Group G: paths and file operations

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `WORKTREE_PATH_BYTES_MAX` (path) | 4,096 | Keep | OS | Typed error | — |
| `WORKTREE_PATH_COMPONENTS_MAX` (path) | 256 | `WORKTREE_PATH_BYTES_MAX / 2` = 2,048 | Arithmetic: one byte and one separator for each component | Typed error | tui `FILE_SIDEBAR_DEPTH_MAX` (already derived) |
| `WORKTREE_SYMLINKS_MAX` (path) | 40 | Keep | OS; `cap-std` uses the same value | Typed error | none |
| `TREE_NAME_BYTES_MAX` (tui/tree.rs) | 255 | Keep | OS | Typed error | none |
| `MUTATION_PATHS_MAX`, `FILE_CLIPBOARD_PATHS_MAX`, embed `WORKSPACE_OPERATION_PATHS_MAX` | 128 | Remove | ST: the user marks rows of the tree | None | each other |
| `SAME_DIRECTORY_COPY_CANDIDATES_MAX` (mutation.rs) | 128 | Remove; list the directory once and take the first free name | Arithmetic: n + 1 names always hold a free one | None | none |
| `COPY_ENTRIES_MAX` | 4,096 | Remove | CFG; a worker copies into a staged place. **Verify** `Ctrl-C` stops the copy before its commit point and removes the staged part | Wait notice; `Ctrl-C` | D-024 |
| `COPY_DEPTH_MAX` | 32 | Remove; the walk already uses a stack and copies a link as a link | ST: the path bound | Path refusal | components |
| `ROOT_WALK_ANCESTORS_MAX` (kvim/main.rs) | 64 | Remove. **Verify** the walk is lexical | ST: a path has a finite number of ancestors | "No project root" message | none |

## Slice 29

### Group A: files, undo, recovery

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `BUFFER_BYTES_MAX` (core), `FILE_BYTES_MAX` (settings) | 4 MiB | Temporary | — | The present refusal message | every "= file bound" row |
| `RECOVERY_BYTES_MAX` (settings) | = file bound | Keep, derived | ST | "No crash protection" notice | file bound |
| `RECOVERY_RECORD_BYTES_MAX` (workspace/recovery.rs) | 4 MiB + 128 KiB | `RECOVERY_BYTES_MAX + RECOVERY_HEADER_BYTES + WORKTREE_PATH_BYTES_MAX`. **Verify** the record layout has no further field | Arithmetic | A damaged record is listed, never deleted | file bound, path bound |
| `RECOVERY_NAMES_MAX` (recovery/slot.rs) | 8 | 588; the index becomes `u16`; find records by one directory listing, not 588 probes | NV swap names | The approved D-018 message with the new number | D-018 amendment |
| `UNDO_HISTORY_ENTRIES_MAX` (core/history.rs) | 1,000 | Keep | NV | The oldest step goes; `u` there shows a message | — |
| `UNDO_HISTORY_BYTES_MAX` | 16 MiB | Remove | NV: memory only; 1,000 steps of bounded texts | None | none |
| `BUFFERS_MAX` (workspace/buffer.rs) | 128 | Remove | NV: no buffer limit; identifiers are `u32` | The system refuses a descriptor or memory; kvim shows the cause | next row |
| `RECOVERY_FAILURES_MAX`, `INDETERMINATE_PATHS_MAX`, `RELOAD_TARGETS_MAX`, `RECOVERY_EVENT_QUEUE_CAPACITY`, `LANGUAGE_DISPATCH_MAX`, `DRAINED_EVENTS_MAX` | 128 or derived | Remove | ST: one entry for each loaded buffer | Nothing is dropped | `BUFFERS_MAX` |
| `UNDO_FILE_STEPS_MAX`, `UNDO_FILE_CHANGE_BYTES_MAX`, `UNDO_FILE_BYTES_MAX` | 64 / 1 MiB / 8 MiB | Temporary | — | "Oldest change" message after a restart | — |

### Group H: Git status (the diff rows left with the view)

| Constant (workspace/git.rs) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `GIT_STATUS_DEADLINE` | 5 s | Remove | D-023; the exit cancels | Older marks stay with a "not current" state | watcher item in Open Items |
| `GIT_STATUS_ENTRIES_MAX`, `GIT_STATUS_OUTPUT_BYTES_MAX`, and the use of `PROCESS_OUTPUT_BYTES_MAX` for the tracked listing | 4,096 / 1 MiB / 16 MiB | Remove; capture without a byte bound | ST: the listing is as large as the Git index, which Git itself holds; nvim-tree reads it whole | No mark is missing. This closes the "gate for the first release" item | group D output row |
| `GIT_PREFIX_OUTPUT_BYTES_MAX` | 8 KiB | Answer lines × (`WORKTREE_PATH_BYTES_MAX` + 1) | OS | "Status not available" message | path bound |
| `GIT_PATH_DEPTH_MAX` | 64 | Remove | ST: the loop reads the components of one path | None | none |

### Group I: highlighting, markup, formatting

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `ANALYSIS_SOURCE_BYTES_MAX`, `ANALYSIS_SOURCE_LINES_MAX` (language/editor.rs) | 4 MiB / 100,000 | Remove; the line cap leaves a file with many short lines without colors today | ST: the buffer bound covers both | None | D-026 engine rule (next plan) |
| `ANALYSIS_NODES_MAX`, `ANALYSIS_HIGHLIGHT_SPANS_MAX`; syntax `SPANS_DEFAULT`, `SYNTAX_ERRORS_DEFAULT` | 1,000,000 / 750,000 / 750,000 / 1,000 | Remove; the span values rest on a measurement | ST: the text bounds the tree and the spans; a newer revision cancels | Plain text until the analysis ends | none |
| `ANALYSIS_DEPTH_MAX`; syntax `PARSE_DEPTH_DEFAULT`, `CAPTURE_DEPTH_DEFAULT` | 128 | Remove, only together with walks that use a `TreeCursor` loop | ST | None | none |
| `PARSER_WORK_DEFAULT` (syntax) | 100,000 | Remove | ST: the cancel signal stops a parse | None | none |
| `SOURCE_BYTES_DEFAULT` (syntax) | 4 MiB | Remove the default | ST: the caller holds the slice | None | none |
| `ANALYSIS_DEADLINE` | 2 s | Remove. **Verify** every parse reads the cancel signal (`gap-syntax.md`: the third one did not) | D-023 | Plain text meanwhile | none |
| `BUNDLED_LANGUAGES_MAX`, `HIGHLIGHT_CACHE_ENTRIES_MAX` (syntax) | 32 / 32 | Catalog length; the cache evicts nothing | ST: one query for each language | Compile-time check | each other |
| `LANGUAGE_ADAPTERS_MAX`, `LANGUAGE_PROFILES_MAX`, `LANGUAGE_NAMES_MAX`, `LANGUAGE_SELECTOR_BYTES_MAX`, `LANGUAGE_SERVICE_ID_BYTES_MAX`, `LANGUAGE_SERVERS_MAX`, `LANGUAGE_ROOT_MARKERS_MAX`, `FORMATTER_ARGS_MAX`, tui `HOST_PROGRAMS_MAX` | 64 … 4 | Remove | ST: declared tables | None | none |
| `LANGUAGE_INITIALIZATION_OPTIONS_BYTES_MAX`, `LANGUAGE_WORKSPACE_SETTINGS_BYTES_MAX` | = message | Keep, derived | ST | Refused at the declaration | `LSP_MESSAGE_BYTES_MAX` |
| `FORMATTER_OUTPUT_BYTES_MAX` (formatter.rs) | 8 MiB for both streams | `BUFFER_BYTES_MAX` for each stream, counted separately | ST: the formatted text must fit a buffer | The present message | file bound |
| `MARKUP_NESTING_DEPTH_MAX` | 8 | Keep; a layout value, the text stays | — | No further indent | none |
| `MARKUP_SOURCE_BYTES_MAX`, `MARKUP_BLOCKS_MAX`, `MARKUP_PIECES_MAX`, `MARKUP_FENCE_SOURCE_BYTES_MAX`, `MARKUP_FENCE_SPANS_MAX`, `MARKUP_FENCES_MAX` | 16 KiB … 16 | Temporary | — | The "clipped" note | float rows of group K |

### Group J: language servers

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `LSP_MESSAGE_BYTES_MAX` (lsp/protocol.rs) | 8 MiB | 2,147,483,647; the reader allocates as the bytes arrive, so a false header costs nothing. Today a 4 MiB document that needs escapes cannot be sent | LSP | The session ends with a message that names the size | a `didOpen` of a full document fits |
| `LSP_HEADER_BYTES_MAX` | 256 | Constant expression: the two defined fields with a length of 10 digits | LSP | The session ends with a message | row above |
| `LSP_REQUESTS_MAX` | 1,000,000 | 2,147,483,647; then the identifier starts at 1 again and skips a pending one | LSP | None | none |
| `LSP_INPUT_BYTES_MAX`, `LSP_OUTPUT_BYTES_MAX`, `LSP_MESSAGES_MAX` | 512 MiB / 512 MiB / 4,000,000 | Remove; a long session reaches them and dies | NV | None | none |
| `LSP_DOCUMENT_BYTES_MAX` (lsp/diagnostics.rs) | 4 MiB | Temporary | — | — | relation test in `kvim-language` |
| `LSP_REQUEST_BYTES_MAX`, `LSP_DIAGNOSTIC_REFRESH_PULLS_MAX` | 16 MiB / 8 | Remove | ST: the host cancels a headless request (slice 16b) | None | none |
| `LSP_RELATED_INFORMATION_MAX`, `LSP_DIAGNOSTIC_MESSAGE_BYTES_MAX`, `LSP_RESULT_ID_BYTES_MAX`, `LSP_FORMAT_EDITS_MAX`, `LSP_PROGRESS_CHARS_MAX` | 64 / 8 KiB / 256 / 4,096 / 128 | Remove; a long progress report is dropped silently today | ST: the message bound covers each; the view clips | Clipped with a mark | message bound |
| `LSP_CONTENT_CHANGES_MAX` (language/session.rs) | 4,096 | Remove; send the changes, or the complete text when that is smaller | ST | None | none |
| `LSP_SERVER_LANGUAGES_MAX`, `LSP_LANGUAGE_BYTES_MAX`, `LSP_SERVER_SOURCE_BYTES_MAX` | 16 / 64 / 64 | Remove | ST: declared tables | None | none |
| `LSP_SERVER_PROGRAM_BYTES_MAX` (process.rs) | 4 KiB | `WORKTREE_PATH_BYTES_MAX` | OS | Refused at the start with a message | path bound |
| `LSP_SERVER_ARGUMENTS_MAX`, `LSP_SERVER_ARGUMENT_BYTES_MAX`, `LSP_SERVER_COMMAND_BYTES_MAX` | 64 / 16 KiB / 64 KiB | Remove | OS: the system refuses a command that is too long | The failed-start message | none |
| `LSP_STDERR_BYTES_MAX` | 64 KiB | Remove; each line is one log entry | NV: the log ring bounds it | The oldest log entry goes | `LOG_ENTRIES_MAX` |
| `LSP_STDERR_LINE_BYTES_MAX` | 1,024 | = `STDERR_CHUNK_BYTES` | ST: one read gives one entry | A longer line continues in the next entry | none |
| `LSP_ENVELOPE_QUEUE_CAPACITY`, `LSP_EVENT_QUEUE_CAPACITY` | 256 / 256 | 1, and every send waits; a `try_send` drops a report today | ST: back-pressure | The reader waits | `LSP_MANAGER_QUEUE_CAPACITY_MAX` goes |
| `LSP_REQUEST_QUEUE_CAPACITY` (language/session.rs), `LANGUAGE_OUTBOX_MAX` (tui/language.rs) | 64 / 64 | Remove; no fixed size | NV; precedent 17a (write queue); one request for each transition | No request is dropped; the "open every document again" path goes | none |
| `LSP_SHUTDOWN_DEADLINE`, `LSP_FORCED_CLEANUP_DEADLINE`, `LSP_PROJECT_CLOSE_DEADLINE` | 250 ms / 250 ms / 2 s | Remove; kvim sends `shutdown` and `exit`, ends the process group, and a task without a deadline collects the child | NV: no wait at exit | None | slice 17d |
| `LSP_PROJECTS_MAX`, `LSP_SESSIONS_MAX`, `LSP_OPEN_DOCUMENTS_MAX`, `LSP_MANAGER_PROCESSES_MAX`, `LSP_MANAGER_DOCUMENTS_MAX` | 8 / 16 / 64 / 64 / 256 | Remove | ST: one document for each loaded buffer, one session for each declared server in use, one project for each root | The system refuses a process; kvim shows the cause | `BUFFERS_MAX` |
| Command channel (process.rs:458), `serde_json` depth | 2 / 128 | Keep; name both in code | ST (the sender waits); dependency fact | A deeper message is malformed, and the session says so | none |

### Group K: interface and host interface

| Constant (file) | Now | Decision | Anchor or limit-free design | Visible at the bound | Must agree with |
|---|---|---|---|---|---|
| `JUMPS_MAX` (tui) | 100 | Keep | NV | The oldest jump goes | none |
| `LOG_ENTRIES_MAX` (tui/log.rs) | 256 | 500 | NV | The oldest entry goes | LSP stderr row |
| `MESSAGE_CHARS_MAX`, `LOG_ENTRY_CHARS_MAX` (tui) | 512 | Remove, after slice 26 | D-016: a message wraps | A full screen ends with a mark that names `:logs` | slice 26 |
| `ROW_SCAN_CHARS_MAX` (tui/cells.rs, embed/lib.rs) | 65,536, two owners | Remove; a row reads to the right edge of its window. Today text behind 64 Ki characters of one line cannot be shown | NV | None | Gate G-1 |
| `WINDOWS_MAX`, `SPLIT_DEPTH_MAX`, `COMPOSED_SURFACES_MAX` (ui) | 64 / 16 / 67 | Remove; the tree walks (`collect_ids`, `leaf_path`) become loops | NV `E36`; `SplitError::AreaTooSmall` already exists | "The window is too small to split" | none |
| `SIDEBAR_WIDTH_MAX_CELLS` (ui/window.rs) | 200 | Remove | ST: the screen width | The width stops | none |
| `LIST_VIEWPORT_LINES_MAX`, `SIDEBAR_ROWS_MAX`, `SIDEBAR_ROW_LINES_MAX`; `FILE_SIDEBAR_ROWS_MAX` (tui, embed) | 1,048,576 / 65,536 / 8 | Remove; totals use saturating `usize`, and a row is as tall as the sidebar at most | ST | A taller row clips with a mark | tree rows of group F |
| `SIDEBAR_ROW_DEPTH_MAX`, `SIDEBAR_SECTIONS_MAX`, `SIDEBAR_LABEL_CHARS_MAX`, `SIDEBAR_ACTION_CHARS_MAX`, `SIDEBAR_ROW_DRAWS_MAX`; `FILE_SIDEBAR_LABEL_CHARS_MAX` | 16 / 64 / 512 / 32 / 64 | Remove | ST: the sidebar clips at its width | Clipped with a mark | none |
| `FILE_SIDEBAR_ROOT_LABEL_BYTES_MAX`, `FILE_SIDEBAR_DEPTH_MAX` | derived | Keep | Arithmetic from the path bound | — | path bound |
| `SOURCE_LINE_MAX` (embed) | 1,000,000 | 2,147,483,647 | NV, LSP | Typed error to the host | none |
| `SOURCE_CHANGE_RANGES_MAX`, `SOURCE_ANNOTATIONS_MAX`, `SOURCE_ANNOTATION_MESSAGE_CHARS_MAX` (embed) | 256 / 256 / 4,096 | Remove. **Verify** the draw looks up only the visible lines | ST: the host's own list | Clipped with a mark | none |
| `EDITOR_EVENTS_MAX` (tui/embed.rs), embed `EVENT_CAPACITY_MAX` | 64 | Remove the fixed size | ST: one mandatory event for each operation that the host started and did not drain yet | Nothing is refused | `BUFFERS_MAX` removal |
| `BAND_SEGMENTS_MAX`, `TABS_MAX`, `WHICH_KEY_HINTS_MAX`, `WHICH_KEY_TEXT_CHARS_MAX`, `WHICH_KEY_LEGEND_ENTRIES_MAX` (ui) | 16 / 32 / 256 / 128 / 8 | Remove | ST: the caller's list; pages and clipping exist | Clipped with a mark | none |
| `DIALOG_QUESTION_CHARS_MAX`, `DIALOG_BODY_LINES_MAX`, `DIALOG_BODY_LINE_CHARS_MAX`, `DIALOG_CHOICES_MAX`, `DIALOG_CHOICE_LABEL_CHARS_MAX`, `DIALOG_CHOICE_DESCRIPTION_CHARS_MAX`, `DIALOG_DIRECT_KEYS_MAX` | 512 … 8 | Remove | ST: the dialog wraps and clips | Clipped with a mark; "window too small" (D-005) | none |
| Layout values: `COMPLETION_ROWS_MAX`, `COMPLETION_COLUMNS_MAX`, the `DIALOG_*_ROWS/COLUMNS_MAX` values, `TAB_LABEL_CHARS_MAX`, `WHICH_KEY_COLUMN_ROWS_MAX`, `SIDEBAR_WIDTH_MIN_CELLS`, `SPLIT_WEIGHT_TOTAL`, `SPINNER_FRAME_MIN`, `FLOAT_LIST_FIELD_CELLS_*` | — | Keep; not limits, the content stays reachable. The comment of each says so | — | Scroll or clip mark | none |
| `FLOAT_ROWS_MAX`, `FLOAT_COLUMNS_MAX`, `FLOAT_SOURCE_ROWS_MAX`, `FLOAT_SOURCE_CHARS_MAX` (tui/language.rs) | 16 / 96 / derived | Temporary | — | The note row | markup rows |

## Temporary values (comment "temporary, D-022"; the plan "Remove the remaining limits" owns them)

Large-file design (D-026, gate G-1):
- `BUFFER_BYTES_MAX` and `FILE_BYTES_MAX` (4 MiB), with the derived `COPIED_TEXT_BYTES_MAX`, `REGISTER_BYTES_MAX`, `RECOVERY_BYTES_MAX`, `RECOVERY_RECORD_BYTES_MAX`, `IGNORE_FILE_BYTES_MAX`, `FORMATTER_OUTPUT_BYTES_MAX` and the held-paste sum.
- `LSP_DOCUMENT_BYTES_MAX` (4 MiB).
- `UNDO_FILE_STEPS_MAX`, `UNDO_FILE_CHANGE_BYTES_MAX`, `UNDO_FILE_BYTES_MAX`: they wait for an undo file that stores edits. The step count then becomes `UNDO_HISTORY_ENTRIES_MAX`.
- Three removals of this plan read a whole line or buffer on the event loop: the text-object scan, the row scan, and the tree and span sizes of an analysis. The large-file design must replace them before the bound rises.

Other design changes of that plan (not large files):
- Streamed process output and lists that load rows on demand: `RIPGREP_MATCHES_MAX`, `RIPGREP_OUTPUT_BYTES_MAX`, `PICKER_CANDIDATES_MAX`, `SELECTOR_CANDIDATES_MAX`, `WALK_FILES_MAX`. Until then the list shows its first part and says so.
- A float that scrolls: `FLOAT_ROWS_MAX`, `FLOAT_COLUMNS_MAX`, `FLOAT_SOURCE_ROWS_MAX`, `FLOAT_SOURCE_CHARS_MAX`, and the six `MARKUP_*` bounds except the nesting depth.

## Constants in no group

- Not limits; state the reason in the comment: `PROCESS_READ_CHUNK_BYTES`, `PROCESS_READ_RESERVE_BYTES`, `STDERR_CHUNK_BYTES`, `LINE_BYTES_TYPICAL` (buffer sizes); `JOB_QUEUE_CAPACITY` and `TERMINATION_QUEUE_CAPACITY` (1, the sender waits); `FULL_PAGE_OVERLAP_ROWS` (2, as `Ctrl-F` in Neovim); `SOURCE_PRESENTATION_CONTEXT_ROWS`, `RECOVERY_HEADER_BYTES`, `SCOPE_COUNT`, and the `*_CELLS`, `*_ROWS` and `*_GAP` layout constants.
- The `frames` channel in lsp/process.rs:818 is unbounded by slice 17a. Name that in its comment.
- `RuntimeLimits::default` clamps the worker count to 8; that clamp goes with group D.
- Test support in production files: `PIPE_BYTES` and `TEST_DEADLINE` (30 s) in language/editor/mock.rs, the 30 s guard in workspace/temp.rs, and `SHUTDOWN_DEADLINE` (10 s) in tui/embed_tests.rs. Slice 35 owns them; a guard that only ends a failing test is not a product limit.
- `SEQUENCES_NORMAL` (D-021): keep 40. The reason becomes "the fixed seeds reach each required state", and the test must assert it; the run time leaves the reason.

## Ledger and rule changes to record (no question)

- D-017: 16,380 held inputs, and the paste sum.
- D-018: 588 records. Only the number in the approved message changes; show the user the new text.
- D-021: the new reason.
- `AGENTS.md` says "Bound queues, …". After these slices some queues have no number and are bounded by their owners, as slice 17a already does. The sentence needs that wording.
- Show the user a capture before the tree-width and which-key commits (Open Items).

## Question for the user

Q-1. The progress notices in the corner show up to 16 rows, a finished one stays for 2 seconds, and the spinner turns once a second. The comments say this copies a `fidget.nvim` configuration, but the audit notes say your Neovim setup holds no `fidget.nvim` (I did not re-check). Should this look stay as kvim's own design, or do you name a plugin to copy?

Answer (user): keep the values. They are kvim design, and the values come originally from fidget.nvim.

I found no other limit without an anchor or a limit-free design.

## Suggested commits

Slice 27 (parts 1 to 4 can run in parallel; 5 to 7 are serial):
1. `kvim-core`: transaction count and indent cap (TXT-12).
2. `kvim-editor`: search query, insert bytes, text-object scan.
3. `kvim-settings`: pending keys 50, mouse maxima, comment fixes. The tree-width and which-key defaults go in a separate commit after the capture.
4. `kvim-ui` line input, then `kvim-input` command line.
5. `kvim-tui` held input: 16,380, the paste sum, `docs/decisions.md`.
6. `kvim-keymap`, then `kvim-input` profile, then `kvim-embed` composition: binding tables, scopes, labels, pointer ticks, sequence 50, `PASTE_BYTES_MAX`.
7. `COUNT_MAX`: `kvim-editor` count costs, then `kvim-input` clamp, then the value.

Slice 28 (1 to 5 can run in parallel; they touch different files):
1. `kvim-path`: components 2,048.
2. `kvim-runtime/lib.rs`: deadline defaults, output bounds for each stream, permits, result queue; then the Tokio statements in `kvim` and `kvim-embed`.
3. `kvim-runtime/watch.rs`: group E.
4. `kvim-workspace` walk.rs and tree.rs.
5. `kvim-workspace` mutation.rs and clipboard.rs.
6. `kvim-fuzzy`, `kvim-ui` selector query, `kvim-workspace` picker, preview and ripgrep (after 2).
7. `kvim-tui` driver deadlines and completion; `kvim` event errors and root walk; `kvim-embed` derived constants and the migration note (after 2 to 6).

Slice 29 (1 to 6 can run in parallel):
1. `kvim-core`: undo history bytes.
2. `kvim-workspace` git.rs (needs slice 28 part 2).
3. `kvim-syntax`: limits, cache, catalog, cursor walks.
4. `kvim-lsp` protocol.rs: message, header, identifiers, totals.
5. `kvim-lsp` process.rs, project.rs, diagnostics.rs.
6. `kvim-ui`: window, sidebar, list, dialog, tabs, which-key, band.
7. `kvim-language` (after 3 to 5): analysis caps, declared tables, formatter, session queue, progress.
8. `kvim-workspace` buffers, recovery names and record size; then the `kvim-tui` driver and embed queues (`BUFFERS_MAX` chain).
9. `kvim-tui` and `kvim-embed` (after 6 to 8 and slice 26): row scan, log, messages, outbox, `SOURCE_*`, events.
10. Docs, ledger, and the relation tests: one text bound, path depth, pending and sequence keys, message holds a document, worker threads.

Other agents hold uncommitted edits in `kvim-language/src/editor/analysis.rs`, `kvim-syntax/src/highlight.rs`, `kvim-tui/src/driver.rs` and `session.rs`, so the constants there can move before these slices start.
