# Audit Fixes And Dependency Update

Status: Approved
Target workflow: agent-orchestration

## User Requirements

- Find and fix bugs in the code and in the user flows.
- Audit the architecture and make it clean.
- Ground every limit in real use, and follow the new coding rules.
- After the fixes, update all dependencies and add strict license and advisory checks.
- Replicate Neovim and the user's configuration closely in one Rust program (D-007).

## Constraints

- `docs/decisions.md` and `docs/neovim-parity.md` are binding.
- The plan runs on the branch `audit-fixes`. Nobody pushes it without a request.
- Fable chooses each limit value before the slice that adds it, and names its anchor. The
  user decides only a limit without an anchor (D-022).
- Each fix has a regression test at the lowest layer that owns the behavior.
- The macOS jobs must pass before the merge.

## Non-Goals

- The missing Neovim keys and plugin features. A separate plan covers them.
- The agent loop. The user describes it after this work.

## Relevant Context

- Audit reports, reproductions, and patches: `/home/ko1N/.local/share/kvim-audit-2026-12-25`.
- Audited revision: 85da65c. Line numbers in the reports refer to it.
- The IDs in each slice name the findings in those reports.

## Slice Plan

### Safety checks first

- [x] Slice 1: Repair the checks that can pass without a check
  Goal: The dependency script fails when `cargo tree` fails. The key table test reads whole files. CI runs doctests, nixfmt, and shellcheck.
  Acceptance: Every finding is fixed: CONF-1, CONF-3, CONF-6, CONF-13.
  Verification: Break each guard and see it fail. Run each repaired check.
  Depends on: none
  Parallel: yes - scripts, CI, and test files only

- [x] Slice 2: Inject one state directory
  Goal: Undo and recovery take their directory from the caller. No library reads `HOME` or `XDG_STATE_HOME`. The test suite writes nothing into the real home.
  Acceptance: Every finding is fixed: ARCH-5, CONF-2.
  Verification: Embed and workspace tests with an empty `HOME` that stays empty.
  Depends on: 1
  Parallel: no - the recovery slice builds on it

### Lost work, wrong edits, crashes, and security

- [x] Slice 3: Quit and focus follow D-003 and D-008
  Goal: `:q`, `:q!`, `:qa`, `:qa!`, and `:wq` protect every buffer. After a close, the keys act on the visible window.
  Acceptance: Every finding is fixed: TUI-2, TUI-5, FLOW-1, FLOW-2.
  Verification: Session tests for each command with one and two windows, and a terminal run.
  Depends on: 2
  Parallel: no - session.rs

- [x] Slice 4: Give background work its origin
  Goal: Each pending save, format, paste, jump, and question carries its buffer, window, and revision. An answer never acts on the active buffer by accident.
  Acceptance: Every finding is fixed: TUI-3, TUI-4, TUI-14, TUI-15, TUI-16, TUI-17, TUI-18, TUI-22, TXT-19.
  Verification: Session tests that deliver each answer after a buffer or window change.
  Depends on: 3
  Parallel: no - session.rs

- [x] Slice 5: Keep positions valid after every text change
  Goal: Every window cursor, search match, and drag anchor stays inside the text after an edit, a format, and a reload.
  Acceptance: Every finding is fixed: TUI-1, TUI-7, TUI-8.
  Verification: Regression tests, and a seeded random session test with fixed bounds from the audit.
  Depends on: 4
  Parallel: no - session.rs

- [x] Slice 6: Make crash recovery usable
  Goal: The standalone editor shows the D-005 dialog. No checkpoint replaces an undecided record. A rename keeps the record. A clean buffer deletes it.
  Acceptance: Every finding is fixed: FLOW-3, TUI-10, TUI-11, WS-24. The behavior follows
  D-005, D-018, D-019, and "Crash Recovery" in `docs/neovim-parity.md`. The report
  `recovery-decisions.md` in the audit directory holds the reasons. The work has two
  commits: first the records, the lock, and their life cycle, then the dialog and `:recover`.
  The user approves the dialog on screen before the second commit.
  Verification: A terminal run that kills kvim, reopens the file, and restores the text.
  Depends on: 2, 4
  Parallel: no - session.rs

- [x] Slice 7: Give the pending operator one owner
  Goal: A cancelled operator never runs. The input reducer passes the operator with the completed command.
  Acceptance: Every finding is fixed: TXT-1.
  Verification: `dxj`, `dxG`, `d<Down>j`, and `d` with a click change nothing.
  Depends on: 4
  Parallel: no - session.rs

- [x] Slice 8: Correct operator ranges
  Goal: Ranges respect empty lines, line ends, word ends, and grapheme clusters, as `docs/neovim-parity.md` states.
  Acceptance: Every finding is fixed: TXT-3, TXT-4, TXT-5, TXT-9, TXT-10, TXT-20, TXT-21, TXT-23, TUI-23, FLOW-5.
  Seed 172 of the random session test panics in a Visual operator ("would remove the final
  line terminator") and must pass.
  The normal tests run 40 rounds of that test, and the 600 rounds stay ignored (D-021).
  `dj` on the last line and `dk` on the first line change nothing, as in Neovim. The random
  session test needs no exclusion for empty buffers.
  Verification: Editor tests with expected values from a real `nvim` run.
  Depends on: 7
  Parallel: no - shares kvim-editor with 9 to 11

- [x] Slice 9: Use one definition of a line end
  Goal: Only LF and CRLF end a line. A mixed file keeps each ending. A save ends text with a line ending. A format edit changes the correct line.
  Acceptance: Every finding is fixed: LANG-4, TXT-11, TXT-16, WS-10, FLOW-15.
  Verification: Core, workspace, and language tests with a form feed, U+2028, CRLF, and mixed files.
  Depends on: 8
  Parallel: no - core contract

- [x] Slice 10: Model one Insert session
  Goal: Block insert, undo, `.`, a count, and the cursor after `Esc` act as Neovim does.
  Acceptance: Every finding is fixed: TXT-2, TXT-18, FLOW-13, FLOW-16, FLOW-20, EMB-7.
  Verification: Editor tests with expected values from a real `nvim` run.
  Depends on: 9
  Parallel: no - kvim-editor

- [x] Slice 11: Correct registers and the clipboard
  Goal: A copied block keeps its shape. A paste never uses an older clipboard. A large yank does not panic. `Y` yanks to the line end.
  Acceptance: Every finding is fixed: TXT-6, TXT-7, TXT-8, TXT-15, TXT-17, TXT-22.
  Verification: Clipboard tests with a tool that stays alive, and one run with a real clipboard tool.
  Depends on: 10
  Parallel: no - kvim-editor

- [x] Slice 12: Stop Git reads from starting programs
  Goal: No repository configuration starts a program when kvim opens a folder. A file with a filter shows as not checked (D-013).
  Acceptance: Every finding is fixed: WS-1, WS-14.
  Verification: A test repository with clean, process, and lazy-fetch commands leaves no marker file.
  Depends on: 1
  Parallel: yes - kvim-workspace git files only

- [x] Slice 12b: Read each submodule with the same protection
  Goal: An uncommitted change inside a submodule shows as modified in the tree and in the review (D-025).
  Acceptance: Each submodule, also a nested one, gets its own guarded read. No configuration of a submodule starts a program. `?` stays only for content that kvim cannot check.
  Verification: A test repository with nested submodules that name filter and monitor commands leaves no marker file.
  Depends on: 12
  Parallel: no - the status read and the diff capture

- [x] Slice 13: Open and save files safely
  Goal: A named pipe never blocks kvim. Private files stay private. `:w <path>` and `:w!` work. D-009 and D-010 apply. The command line uses clap and accepts any file name.
  Acceptance: Every finding is fixed: WS-2, WS-8, WS-11, WS-15, WS-20, WS-23, FLOW-7, FLOW-8, FLOW-14, CONF-8.
  Verification: Workspace tests, and terminal runs for the pipe, `:w!`, and an outside link.
  Depends on: 9
  Parallel: no - shares file.rs with 6 and 9

- [x] Slice 13c: Open and save files outside the workspace
  Goal: `:e`, `:w`, and links reach every file that the user names (D-010, D-027). The host of an embedded editor can keep the border.
  Acceptance: Undo, recovery, outside changes, and language servers have a recorded rule for an outside file. The tree, the search, and the Git marks stay inside the workspace.
  Verification: Workspace and session tests with two roots, consumer check, and terminal runs against Neovim.
  Depends on: 13
  Parallel: no - session.rs and the file target

- [x] Slice 13b: Stop waiting work with `Ctrl-C`
  Goal: D-023 and D-024 apply to file operations, formatters, and quits. A wait of more than 1 second shows its reason. Each later slice uses the same mechanism for its own work. `:wa` continues after a failed write, and names it, as `docs/neovim-parity.md` states.
  Acceptance: No open, reload, format, or save can lock the user in. `Ctrl-C` during `:wq` stops as Neovim does, from a real run. The user approves the message texts.
  Verification: Tests with a paused clock and a file operation that never ends, and terminal runs.
  Depends on: 13
  Parallel: no - session.rs

- [x] Slice 14: Protect prompts and questions
  Goal: A pasted line break never enters a prompt. No key answers a question that is not visible.
  Acceptance: Every finding is fixed: FLOW-4, FLOW-6, TUI-20, EMB-17.
  Verification: Tests at 20x6 and 30x8 cells, and paste tests for each prompt.
  Depends on: 6
  Parallel: no - session.rs

### Remaining bugs

- [x] Slice 15: Correct tree changes
  Goal: A rename waits for a running save and acts on the entry that the prompt named. A case-only rename works.
  Acceptance: Every finding is fixed: TUI-9, TUI-12, WS-5, WS-18, WS-19, FLOW-11, FLOW-12.
  Verification: Workspace and session tests.
  Depends on: 13
  Parallel: no - session.rs

- [x] Slice 16: Correct language requests
  Goal: Every request ends with one outcome. A diagnostics request never reports broken code as clean, and it never reports a finding of an older text. The real language-server test cannot pass without a finding. Equal numbers from two servers do not collide. A format at the end of a file works.
  Acceptance: Every finding is fixed: KG-5, KG-6, CONF-4, LANG-1, LANG-2, LANG-3, LANG-8, LANG-9, LANG-13, LANG-14, LANG-16, FLOW-17.
  Verification: Language tests with the mock server.
  Depends on: 4, 9
  Parallel: yes - kvim-language and kvim-lsp, after a check of session.rs edits

- [x] Slice 16b: Replace the limits of language requests
  Goal: A language request has no deadline. A cursor move, a newer request, or `Ctrl-C` cancels it at the server, and a notice shows the wait. Diagnostics of an older text show a "not current" state. The bounds without an anchor go away.
  Acceptance: `LSP_REQUEST_DEADLINE`, `LSP_DIAGNOSTIC_DEADLINE`, `LSP_PENDING_REQUESTS_MAX`, `LSP_LOCATIONS_MAX`, `LSP_HOVER_BYTES_MAX`, `LSP_DIAGNOSTICS_MAX`, and `LSP_DIAGNOSTIC_PULL_DELAY` follow the anchored decisions (D-022, D-023).
  Verification: Language and session tests with the mock server.
  Depends on: 16
  Parallel: no - session.rs and the language session

- [x] Slice 16c: Name the replaced ranges and the history states of a change
  Goal: Each transaction, undo, and redo of a buffer names the character ranges that it replaced, and the state of the undo history that it left and reached. This is the first part of the former slice 16c, which grew above 300 changed lines.
  Acceptance: `TextBuffer::text_splices` and `TextBuffer::history_move` hold for a transaction, a joined undo step, an undo, a redo, and a history that drops its oldest step.
  Verification: Tests of `kvim-core`.
  Depends on: 16b
  Parallel: yes - kvim-core

- [x] Slice 16c2: Let findings follow the edits
  Goal: A finding keeps its text while the user edits other lines, as in Neovim, until its server reports again.
  Acceptance: A line that the user adds or removes above a finding moves its mark, its float, and its jump target. Undo moves it back.
  Verification: Session tests, and a comparison with Neovim.
  Depends on: 16c
  Parallel: no - session.rs and the finding index

- [x] Slice 17: Make language processes robust
  Goal: A server that stops reading never blocks kvim. An idle session answers its server. Formatters run in the workspace root. A file outside the workspace that a jump opened joins the session of the server that named it, as in Neovim, so `gd` and hover work there too.
  Acceptance: Every finding is fixed: KG-1, KG-3, KG-7, LANG-5, LANG-6, LANG-7, LANG-10, LANG-11, LANG-12, WS-21. The slice is split into the parts 17a to 17f, because it grew above 300 changed lines.
  Verification: Language and runtime tests with a paused clock.
  Depends on: 16
  Parallel: no - same files as 16

- [x] Slice 17a: Write to a server from its own task
  Goal: A server that stops reading never holds its session, a withdrawn question, or the end of kvim.
  Acceptance: LANG-5 is fixed. The write has no deadline, and its queue has no bound, as in Neovim (D-022, D-023).
  Verification: Tests of `kvim-lsp` and `kvim-language` with a paused clock and a server that reads nothing.
  Depends on: 16c2
  Parallel: no - the language session

- [x] Slice 17b: Answer the server of an idle headless session
  Goal: A headless session answers each server request between two jobs, and it answers the progress and configuration requests that it declared.
  Acceptance: LANG-6, LANG-7, and KG-7 are fixed.
  Verification: Tests of `kvim-lsp` with the mock server.
  Depends on: 17a
  Parallel: no - the language session

- [x] Slice 17c: Start a stopped server again
  Goal: A server that stopped or that was missing starts again at the next open of a document of its language, as in Neovim. The restart count and the handshake deadline go away.
  Acceptance: KG-1 is fixed.
  Verification: Tests of `kvim-lsp`, `kvim-language`, and `kvim-tui`.
  Depends on: 17b
  Parallel: no - the language session

- [x] Slice 17d: Own each child process and its children
  Goal: A server runs in its own process group, and kvim ends the group. A formatter runs in the workspace root. A child that ends before it reads its input reports its status. The standalone program repairs an inherited ignored `SIGCHLD`.
  Acceptance: KG-3, LANG-12, and WS-21 are fixed, and the open item about `SIGCHLD` is closed.
  Verification: Tests of `kvim-lsp`, `kvim-runtime`, `kvim-language`, and the binary.
  Depends on: 17c
  Parallel: no - the process code

- [x] Slice 17e: Serve each buffer, and read a range behind the text
  Goal: Each loaded buffer has a document at its server. An end position behind the document means the end of the document.
  Acceptance: LANG-10 and LANG-11 are fixed.
  Verification: Tests of `kvim-lsp` and `kvim-language`.
  Depends on: 17d
  Parallel: no - the language session

- [x] Slice 17f: Serve a file outside the workspace
  Goal: A file outside the workspace that a jump opened joins the session of the server that named it, so `gd` and hover work there.
  Acceptance: The goal holds for a definition target outside the root.
  Verification: Tests of `kvim-language` and `kvim-tui`.
  Depends on: 17e
  Parallel: no - session.rs and the language session

- [x] Slice 18: Move search and analysis off the event loop
  Goal: One edit never scans the whole text on the event loop. A failed analysis does not repeat. `n` reaches every match.
  Acceptance: Every finding is fixed: ARCH-1, TXT-13, TXT-14, TUI-6, LANG-15.
  Verification: Tests that count scanned lines, and one measurement at 4 MiB.
  Depends on: 5, 9
  Parallel: no - session.rs
  Parts, each with its own commit:
  - [x] The list of lone carriage returns follows each change (5e74b65).
  - [x] ARCH-1, TXT-13, TXT-14: no match list. `n` scans from the cursor, and a window marks
    its visible lines (a079c85).
  - [x] TUI-6: a failed analysis is final for its revision. The worker copies the text
    (91e2f5d).
  - [x] LANG-15: the highlight reads the tree of the analysis (D-033, a4dce65).
  Measurement at 4 MiB (release build, one machine, 53,771 lines of Rust; it sets no limit):
  one typed character with an active search takes 0.03 ms, the request for the analysis
  2 ms, and a frame 0.4 ms. `n` to a match on the next line takes 0.01 ms, and `200n` 0.7 ms.
  `n` for a query without a near match reads the text one time, in about 20 ms. One
  analysis took 0.9 s with three parses. Now a full one takes about 0.75 s and one after a
  small edit about 0.65 s: 0.27 s for the incremental parse and 0.35 s for the query walk.

- [x] Slice 18b: Split session.rs into files (pure moves)
  Goal: The `impl Session` blocks and their tests live in files under
  `crates/kvim-tui/src/session/`, one file for each part. No type and no behavior changes.
  Slices 30 to 32 then give each part its own state type.
  Acceptance: Each step is one commit of verbatim moves. `session.rs` keeps the struct,
  the constructors, `handle_event`, `tick`, `draw`, `dispatch_command`, `settle`, and the
  accessors.
  Verification: `cargo check -p kvim-tui --all-targets` without a warning after each step,
  and an equal number of listed tests. At the end, the kvim-tui library tests and the
  kvim-embed library tests with `worktree`, one time.
  Depends on: 18
  Parallel: no - session.rs
  Done in the commits 153dd83 to 1a87ffa. `session.rs` holds 1,683 lines. The test list
  kept its 942 tests (947 with all grammars) and each test name. The moves changed only
  imports, visibility (`pub(super)`, `pub(in crate::session)`, `pub(crate)`), two paths
  through `super`, and the line breaks that rustfmt sets for a longer signature.
  `test_support.rs` holds the shared fixtures. `file_ops/open.rs` absorbed `files.rs`.
  `language_state.rs`, `language_wait.rs`, `tree_change.rs`, and `question.rs` stay
  separate files, because a join is no verbatim move of one file. `session_tests.rs`
  keeps 37 tests of the root: modes, which-key, windows, deadlines, and operators.
  Three structural checks read `session.rs` by name. They now read `session/analysis.rs`
  and `session/confirm.rs`, and the module scan of `driver_tests.rs` reads each directory.

- [x] Slice 19: Correct the file watcher and change detection
  Goal: A recreated directory is watched. A new file is not reported as deleted. Ignore rules match by path component. The check for a changed file also finds a replaced file with an equal size and modification time, for example after a copy over an open file that `Ctrl-C` released.
  Acceptance: Every finding is fixed: WS-4, WS-7, WS-9, WS-16, FLOW-10.
  Verification: Runtime and workspace tests.
  Depends on: 12
  Parallel: yes - watch.rs, walk.rs, request.rs
  Done in the commits 5784a69 to 723f5bd. The closeout slice runs the watcher tests on
  macOS, because the watch of a returned directory and the lost-event report depend on the
  platform.

- [x] Slice 20: Remove the diff view
  Goal: The diff view, its keys, its Git capture, and its public interfaces are gone (D-030). It runs before slice 16c, because each later slice then changes less code.
  Acceptance: No code, test, fixture, example, feature, dependency, or document serves the view. The Git colors of the file tree stay. The findings WS-3, EMB-5, FLOW-9, TUI-13, TUI-19, and TUI-21 end with the view, or are fixed where their code stays.
  Verification: Tests of each changed crate, the feature matrix, and the external consumers.
  Depends on: 12, 16b
  Parallel: no - session.rs and the public interfaces

- [x] Slice 21: Correct the pickers
  Goal: A large result shows its first part and says so. The selection follows its entry.
  Acceptance: Every finding is fixed: WS-6, WS-22, EMB-19.
  Verification: Picker and selector tests.
  Depends on: 18
  Parallel: no - session.rs
  Done: 8208f9e, 4408bc1 (D-034). Closeout: the public changes `ProcessRequest::output_overflow`, `ProcessOutput::truncated`, `OutputOverflow`, and the `R: PartialEq` bound of `Selector::set_candidates` need the external consumers and the feature matrix. A truncated output carries the exit code of a killed command; a caller must not read it as a failure.

- [x] Slice 22: Correct the terminal lifecycle
  Goal: `Ctrl-Z` works. Skipped events never end the editor. A worker panic never leaves a broken screen.
  Acceptance: Every finding is fixed: WS-12, WS-13, WS-17, FLOW-18.
  Verification: Terminal tests, and a run in tmux and in one terminal with the kitty protocol.
  Depends on: 13
  Parallel: yes - kvim-terminal and the binary
  Done in the commits 8a5f09f to 116519e. D-032 resolves the panic-hook note: an embedding
  host (Maschine) needs the same rule. It reads `TerminalDamage`, calls the repair, and
  draws again. The check of loaded files at a terminal focus event is not done. Slice 26
  or a later session slice owns it. The closeout slice checks WS-13 in a terminal with the
  kitty protocol, and runs the full kvim-terminal doctests and Clippy.

- [x] Slice 23: Correct scrolling, lists, and search case
  Goal: The rows in `docs/neovim-parity.md` hold.
  Acceptance: Every finding is fixed: EMB-9, EMB-13, TXT-24, TXT-25.
  Verification: Editor and interface tests.
  Depends on: 18
  Parallel: no - session.rs

- [x] Slice 24: Correct the embedded runtime
  Goal: One owner type holds the private runtime. No call panics in a host with several threads. The recovery drain has a natural end.
  Acceptance: Every finding is fixed: EMB-1, EMB-2, EMB-3, EMB-4, ARCH-10.
  Verification: The audit reproductions as tests, in a host with one thread and with several threads.
  Depends on: 6
  Parallel: yes - kvim-runtime and kvim-embed
  Done in the commits 5435801 to 99df212. EMB-2 and the `ReviewSurface` and `ReviewDrain`
  parts of EMB-1, EMB-3, and EMB-4 are void through slice 20. `audit-architecture.md` has
  no label ARCH-10. The slice mapped it to the recovery drain and to the runtime fields
  with `Option` and `expect`.
  Follow-ups: the futures of `WorktreeEditor` become `Send` only after the clipboard state
  drops `Rc` and `dyn SystemClipboard` gets a `Send` bound (kvim-tui, kvim-clipboard). The
  recovery lane still passes `WORKER_DEADLINE_DEFAULT`. That belongs to the deadline
  removal of D-023 in the limits slices.

- [x] Slice 25: Correct the embedded surfaces
  Goal: No comment is lost on reload. Drawing, resize, and view settings are correct.
  Acceptance: Every finding is fixed: EMB-6, EMB-8, EMB-10, EMB-11, EMB-12, EMB-14, EMB-15, EMB-16, EMB-18.
  Verification: The audit reproductions as tests.
  Depends on: 24
  Parallel: no - same crates as 24
  Done in the commits 33b224a to 22d9b1f. EMB-6 and EMB-14 are void through slice 20.
  Closeout risk: a host that matches `WorktreeEvent` or `EditorCommandId` exhaustively
  needs new arms. Build the consumer fixtures.

- [x] Slice 26: Improve messages
  Goal: A message that is too wide continues on more rows (D-016). The reason comes before a long path. An unknown command names the rejected text.
  Acceptance: Every finding is fixed: FLOW-19.
  Verification: Session tests, and screenshots for the user.
  Depends on: 23
  Parallel: no - session.rs

### Limits

- [x] Slice 27: Limits for editing, keys, and settings (groups B and C)
  Goal: Each limit has an agreed value, or it is gone. No limit fails silently.
  Acceptance: Every finding is fixed: TXT-12.
  Each value has an anchor that does not depend on a machine (D-022). `audit-limits.md`
  bases many proposed values on measurements of one machine. Use it for the list and the
  failure behavior only. Fable chooses each value and its anchor, in `limit-decisions.md`
  of the audit directory. Ask the user only about a limit without an anchor.
  The rule also applies to slices 28 and 29, and to each new limit of an earlier slice. The
  file also names the limits that belong to an earlier slice, and the new values for D-017,
  D-018, and D-021. A limit that needs one of its large design changes stays, with a comment
  that marks it as temporary. The plan "Remove the remaining limits" owns it.
  Verification: Tests at and above each limit.
  Depends on: 18
  Parallel: no - session.rs

- [x] Slice 28: Limits for work, watcher, pickers, and file operations (groups D, E, F, G)
  Goal: As slice 27.
  Acceptance: The goal holds.
  Verification: As slice 27, with one run on a large repository.
  Depends on: 27
  Parallel: no - shared settings

- [x] Slice 29: Limits for files, Git, highlighting, servers, and interface (groups A, H, I, J, K)
  Goal: As slice 27. Related limits agree with each other.
  Acceptance: The goal holds.
  Verification: As slice 27. Memory and time at each cap are a check, not a reason.
  Depends on: 28
  Parallel: no - shared settings

### Architecture

- [x] Slice 30: Split `Session`: types, recovery, and pointer
  Goal: Each part owns its state in its own type and file.
  Acceptance: Every finding is fixed: ARCH-2.
  Verification: All kvim-tui tests, with no changed expectation.
  Depends on: 29
  Parallel: no - session.rs

- [x] Slice 31: Split `Session`: source presentation and host command line
  Goal: As slice 30.
  Acceptance: The goal holds.
  Verification: As slice 30.
  Depends on: 30
  Parallel: no - session.rs

- [x] Slice 32: Split `Session`: file operations and explicit states
  Goal: Enums replace the flags that constrain each other.
  Acceptance: Every finding is fixed: ARCH-3, CONF-9.
  Verification: As slice 30, with tests of the legal transitions.
  Depends on: 31
  Parallel: no - session.rs

- [x] Slice 33: Remove copies and keep error causes
  Goal: One owner for each helper. Errors keep their cause.
  Acceptance: Every finding is fixed: ARCH-9, CONF-7, CONF-10, CONF-14.
  Verification: Tests of each changed crate.
  Depends on: 32
  Parallel: no - many crates

- [x] Slice 32b: Split `Session` into testable units (Phase C)
  Goal: Each part is a unit with its own state and behavior, tested without a `Session`. `Session` only coordinates (D-039).
  Acceptance: The goal holds. No unit file names `Session`. `session.rs` is about 330 lines. Every public function of `Session` keeps its signature.
  Verification: All kvim-tui tests with no changed expectation, unit tests of each unit, and `session_random_tests` after every step. The final step runs the deferred checks.
  Depends on: 33
  Parallel: partly - C1 to C3 and C13 to C16 are serial. C4 to C12a run together, each in its own files.
  Steps:
  - C1: Split `session.rs` into `build`, `host_api`, `event_loop`, `keys`, and `dispatch`. Move only.
  - C2: Add `Sinks`, `Env`, and `Effects`. Rename the fields. Keep one-line delegates.
  - C3: Route commands through a private `CommandFamily`. Add `dispatch_tests.rs`.
  - C4: `SearchState` and `PickerSlot`.
  - C5: `PromptState` with `PromptEffect`.
  - C6: `Confirmations` with `ConfirmEffect`.
  - C7: `ClipboardState` with `ClipboardEffect`.
  - C8: `AnalysisState`, `HostCommandLine`, and `SourceView`, one commit each.
  - C9: `InputHold` and `LanguageWait`.
  - C10: `PointerState` press, drag, release, and wheel.
  - C11: `SidebarState` with `TreeEffect`.
  - C12a: `RecoveryState` lanes and events.
  - C12b: `RecoveryState` question and decision with `RecoveryEffect`.
  - C13: `FileOps` core with `FileEffect` and `FileCx`. Needs C6, C9, C11, and C12b.
  - C14: Save, save all, and format before save as effects.
  - C15: Reload, open, discards, tree change, and the quit queries, in two commits.
  - C16: Closeout. Remove single-caller delegates. Add effect-order tests. Run every deferred check.
  Done after slice 33, so it follows that slice here. C13 to C15 built `FileOps` without
  `FileCx` and `FileEffect`; see the Handoff Notes.

- [x] Slice 34: Simplify the embedding interface
  Goal: The duplicate types and the middle layer are gone. D-012 permits breaks with a migration note.
  Acceptance: Every finding is fixed: ARCH-4, ARCH-8.
  Verification: All consumer fixtures.
  Depends on: 33
  Parallel: no - public interface

### Tests, rules, and dependencies

- [x] Slice 35: Remove real time from the tests
  Goal: Tests wait for events or use a paused clock. Simulators cover saves, language sessions, and workers.
  Acceptance: Every finding is fixed: ARCH-7, CONF-5, CONF-17, CONF-24.
  Verification: Three copies of the suite at the same time pass.
  Depends on: 33
  Parallel: yes - test files only

- [x] Slice 36: Turn the rules into checks and correct the docs
  Goal: The docs name the project goal first. CI checks the rules that a tool can check.
  Acceptance: Every finding is fixed: ARCH-6, ARCH-11, CONF-11, CONF-12, CONF-15, CONF-16, CONF-18, CONF-19, CONF-20, CONF-21, CONF-22, CONF-23.
  Verification: Break each new check and see it fail.
  Depends on: 34, 35
  Parallel: no - many files

- [x] Slice 37: Update the dependencies
  Goal: Patches 1 to 4 are applied, adapted to the current code. D-011 holds.
  Acceptance: The goal holds. In `deny.toml`, the `ignore` list of `[advisories]` is empty,
  the four extra `skip` entries are gone, and `wildcards` is `"deny"` again.
  `advisories.yml` gets the daily job for the newest dependencies, after
  `scripts/check-external-consumer.sh` has `--newest-dependencies` (patch 4). The header
  pointer of `deny.toml` is corrected if the ledger gets a supply-chain section.
  Findings of slice 38 for this slice: ratatui 0.30 (`lru` with RUSTSEC-2026-0002 and
  RUSTSEC-2026-0253, `paste`, and the duplicates hashbrown 0.15, unicode-width 0.1,
  rustix 0.38, linux-raw-sys 0.4), pulldown-cmark >= 0.13.6, rustix >= 1.1.6,
  serde_json >= 1.0.157, tokio >= 1.53.3, the yanked pin-project-lite 0.2.17 and
  serde 1.0.229, and `publish = false` for 12 crates.
  Verification: Workspace tests, Clippy, and `cargo deny check`.
  Depends on: 36
  Parallel: no - lock file

- [x] Slice 38: Add the supply-chain checks
  Goal: Patch 5 is applied: `deny.toml`, the CI job, the daily job, and pinned actions.
  Acceptance: The goal holds.
  Verification: Each of the four checks fails on a deliberate violation.
  Depends on: 37
  Parallel: no - lock file
  Done ahead of slice 37 (f9cca0a). The verification was performed: each check fails on a
  deliberate violation.

- [x] Slice 39: Closeout and cleanup
  Goal: The full diff, the docs, and the ledger agree. Throwaway tests are gone. No changed file holds an implicit state machine.
  Acceptance: The goal holds.
  Verification: The full chain on Linux and macOS: format, Clippy, tests, doctests, examples, release build, MSRV, consumers, Nix build, `cargo deny check`.
  Depends on: 38
  Parallel: no - whole tree
  Done on Linux: the chain passed on 2026-12-31 with ab3e96a, and the throwaway tests are
  removed. The user closed the slice and runs the macOS chain and the kitty check of WS-13
  later (see Open Items).

## Risks And Questions

- The limit values in `audit-limits.md` are proposals. No value is agreed.
- The findings that the main agent did not reproduce need a reproduction before a fix.
- The dependency patches start from revision 85da65c, so they need an adaptation.

## Handoff Notes

- Work from top to bottom. Most slices touch `crates/kvim-tui/src/session.rs`, so few can
  run in parallel.
- A slice that grows above about 300 changed lines is split before the work continues.
  A verbatim move counts as zero changed lines for this rule. Verify a move with
  `git diff --color-moved=zebra`.
- The reproductions in the audit directories are throwaway code. Rewrite them as proper
  tests.
- `/tmp` holds the reproductions and is cleared on reboot.
- Phase C steps C13 to C15 did not build `FileCx` and `FileEffect`. The file functions
  need more than six context fields and more than eight effect variants. `FileOps` holds
  the queue and the waiting writes, and the file glue still calls into the session.
  A later plan can add the context and the effects.
- Slice 32b came after slice 33, so the slice list shows it there.
- The user keeps the which-key delay of 500 ms and the tree width of 40 cells (2026-12-31).
  The plugins use 200 ms and 30 cells, and kvim does not follow them.
- Slice 27 left these items:
  - `tab_width` stays 1 to 255 (`NonZeroU8` in four crates), unlike the row of 9,999 in
    `001-limit-decisions.md`. 255 columns are practical. A larger range needs its own change.
  - `PENDING_KEYS_MAX` and `SEQUENCE_KEYS_MAX` are 50, the mapping length of Neovim. A const
    assert in `kvim-input` holds them equal.
  - `WorktreeMergedScope::COUNT` is `usize::MAX`, so `UndeclaredScopes` never fires for the
    merged scope.
  - Gate G-1: the pair scan reads up to the whole buffer on the event loop.
  - The line input measures the prefix and the text before the cursor at each paint. The
    cost is linear in the line length.
- The user answered Q-1 on 2026-12-31: the progress notice values are a kvim design, with
  values originally from `fidget.nvim`.

## Open Items / Follow-ups

- An edit of a formatter or a language server that arrives after `Ctrl-V` `I`, before the
  first typed character, drops the other rows of the block insert. Hold such an edit until
  the Insert session ends. Do it with the slice "Correct language requests".
- A count that repeats typed text runs on the event loop, one input at a time. The slice
  that raises `COUNT_MAX` to 999,999,999 must first calculate the size of the result, so
  that `999999999ix` refuses at once.
- `.` does not repeat a Visual paste. Neovim does.
- Order of the next plans (D-031): this plan, then "Remove the remaining limits" with large
  files, then follow mode with a design round that Fable leads. Maschine comes after
  these three. "Remove the remaining limits" comes directly after this plan,
  because it brings the large files that the user asked for, with Sublime Text as the model
  (D-026). Compare Sublime Text and Neovim first: load with progress, colors, search, undo.
  Evaluate `syntect` first for the colors: the start in the middle of a file without the
  state of the lines before it, saved states for a later start, the pure Rust regex engine,
  the speed on long lines, the size of the syntax files, their licenses, and the rule that
  decides between it and Tree-sitter. It can also cover languages without a grammar. Both engines stay: Tree-sitter for
  smaller files, `syntect` for large and streaming files (D-026).
- Plan "Remove the remaining limits", after this plan (D-022): the design changes DC-3 to
  DC-13 in `limit-decisions.md` that no slice of this plan makes. They include files up to
  2 GiB, lists that load more rows while the user scrolls, and recovery and undo files that
  store only changes. The file states the gate for the file limit.
- The user runs the macOS chain and the kitty check of WS-13 after this plan closes.
- A server answer in UTF-8 with a column behind the end of its line loses the complete
  answer. The protocol says that such a column means the line end. A column that points
  behind the line end characters is read as the next line. Repair it in the slice "Correct
  language requests".
- An external formatter that returns no text changes nothing and shows a failure.
- Diagnostics from `rust-analyzer` (part of the slice "Correct language requests"): an
  empty pull answer counts as final before the `rustc` findings arrive. The server also
  repeats an old `rustc` finding for a newer text. The strict test failed in every run.
  `strict-rust-analyzer-test.patch` and `rust-analyzer-trace` in the audit directory
  hold the test and the trace. The design must separate findings for the live text from
  findings for the file on disk.
- A relative `XDG_STATE_HOME` stops kvim at the start. The slice "Make crash recovery
  usable" applies the row of `docs/neovim-parity.md`.
- The dependency edge check does not fail for a workspace crate without a row in the
  layer table.
- The random session test does not paste a line break into a prompt. The slice "Protect
  prompts and questions" removes that exclusion.
- Neovim moves the entries of the jump list with the text. kvim only clamps them.
- Seeds 332 and 376 of the random session test fail an assertion of the prompt
  geometry (`chrome.rs`). The slice for prompts and questions fixes this.
- Six tests in `editor::markup` need the Rust grammar, and they fail in
  `cargo test -p kvim-language` without a grammar. Select them with the feature
  `grammar-rust`, in the slice "Remove real time from the tests" or before.
- The name of the editor can change before the Maschine integration. The user looks for a
  name that fits Fabrik and Maschine. Ask again before that plan starts, because the name
  is in the command, the crate names, and the state directories.
- Done in slice 26: the terminal reports a gained focus, and the editor checks its loaded files as a workspace change does. Before: kvim had no focus events. Neovim checks the loaded files when its terminal gets the focus
  again. Slice 22 did not add the check. Add it in slice 26 or a later session slice. Until then, kvim checks a
  file outside the workspace at a save, at `:e`, and at a change in the workspace.
- The messages of an open and a save show the full path. Neovim shortens the home directory
  to `~`. Decide this in the slice for the messages.
- The dialog and the completion list drop a control character in a file name, so
  `Delete a<tab>b` reads `Delete ab`. Use the notation of the prompt (`^I`) there too, in the
  slice for scrolling and lists.
- The message of a partly written file names the only copy of the old text. The wrap of long
  messages (D-016) must show this path completely.
- A save by a rename does not keep access lists and extended attributes. Neovim keeps them.
- The recovery question in one line needs 92 columns for `a.txt`, and up to 119 for a changed
  file. A narrower, short window gets the "too small" message. Wrap the question over more
  rows together with the wrap of long messages (D-016).
- An open of a file that does not exist does not show the Neovim message `"a.txt" [New]`.
  Slice 19 fixed the watch-reload part: a file that was absent before is no longer reported
  as `gone from disk`. Add the message with the open and save rules.
- `.gitignore` character classes (`[a-z]`) and backslash escapes are unsupported in the
  ignore patterns of the walk.
- A rename of a directory moves the recovery records of loaded files only. The records of
  other files below it stay under the old path, and kvim does not find them. A fix scans the
  recovery directory, which can need a limit (D-022).
- After an operator key, Neovim reads a click as the motion, keeps the operator through a
  paste, and moves by a WORD for `Ctrl-Left` and `Ctrl-Right`. kvim aborts the operator.
- `d99999j` deletes in Neovim. kvim drops a count above `COUNT_MAX` (9,999) together with the
  operator. Decide this with the limits for editing.
- `session.rs` keeps the active buffer next to the focused window. The `Session` split
  removes the copy (about 100 lines).
- Done in plan 002 ([`002-follow-mode.md`](002-follow-mode.md)): an outside change is one undo step, and `u` brings back the old text. Before: a reload from the disk dropped the undo history of the open buffer. Neovim keeps it, so
  `u` brings back the text before the reload. The next item includes the repair.
- Done in plan 002 ([`002-follow-mode.md`](002-follow-mode.md)): `docs/changes.md` holds the merge rule. Before: one rule for outside changes to an open file (D-020). kvim applies each
  outside change as one undo step and merges it with the unsaved lines. It shows a conflict
  only where both changed the same lines. Maschine works on saved files and gives no file
  seam. A selection prompt first saves a file that holds unsaved changes. This changes the
  section "Reload" of `docs/files.md`. It needs its own design, which the user sees first.
  The design must cover: the base text of a modified buffer, a
  file that another program has written only in part, a change that keeps the size and the
  time, a deleted file, a file that kvim cannot read, the conflict display, the recovery
  record, and the question of D-009.
- A second plain `:w` while a save runs is refused with a message, so an edit between the
  two saves stays unsaved. Neovim writes twice. Let it wait with the open and save rules.
- A write on a file system that does not answer has no deadline. `:qa!` waits for it, so the
  user cannot leave kvim from inside. Decide a way out together with the deadline of a
  write to a language server.
- Held pastes have no bound for their total size. The worst case is 4,096 pastes of 64 KiB,
  which is 256 MiB. Decide a total by D-022 before a slice raises `PASTE_BYTES_MAX`.
- A host that resolves keys itself reads an old mode while kvim holds input. A held command
  also cannot send its request to the host. The slice "Correct the embedded surfaces" needs
  a design for it, for example a public state that tells the host to hold the keys.
- The overwrite question of the file tree opens from a background result, so a key that the
  user typed before can answer it. Decide this with the question of D-009.
- A headless diagnostics request cannot see an error that only the compiler finds, such as
  an unknown name in Rust. `rust-analyzer` finds it with `cargo check` on the saved files.
  Let the caller state that its text is on disk, then send `didSave` and wait for that
  check. This is a new interface, so it needs its own design.
- The headless diagnostics hub runs one job at a time for all files. A job that nobody
  waits for, on a server that never answers, blocks the check of each other file. Keep one
  job for each open document. The bound of the open documents then bounds the jobs.
- `gap-lsp.md` in the audit directory compares the language-server code with Maschine. It
  defines the findings KG-1 to KG-8 and names designs of Maschine for the slices "Correct
  language requests" and "Make language processes robust". Nobody ran a reproduction yet.
- One shared server for JavaScript, TypeScript, and TSX (KG-2), notices about changed files
  to the servers (KG-4), and the language identifiers (KG-8) need a design first.
- Language parity with the user's Neovim setup: Dockerfile, Ansible, and `jsonc` are
  missing, and `cargo.features = all` for `rust-analyzer`.
- `gap-syntax.md` in the audit directory compares the syntax code with Maschine. Slice 18
  used it: one analysis now parses one time (D-033). Its rule for broken trees is open:
  accept an incremental tree only when it has no error.
- Left from slice 18, for the plan "Remove the remaining limits":
  - `n` without a near match reads the complete text on the event loop, one time (about
    20 ms at 4 MiB on one machine). Neovim does the same and stops at `Ctrl-C`. A larger
    file limit needs a worker or a `Ctrl-C` check for this pass.
  - The query walk of an analysis visits the complete tree after each edit, on the worker.
    Restrict it to the changed ranges of the tree, or to the visible lines.
  - `ANALYSIS_DEADLINE` (2 s) and `ANALYSIS_SOURCE_LINES_MAX` have no anchor (D-022, D-023).
    A job that passes the deadline is now final for its text, so it does not repeat.
  - A formatter run and the open of a document at a language server copy the complete text
    on the event loop, one time for each save or open.
  - `SEARCH_QUERY_CHARS_MAX` (256) has no anchor.
  - `Grammar::injections_query` and `Grammar::locals_query` are public fields that no code
    reads (D-033). Remove them with the next change of that interface.
- Wrong colors: Go functions, Python methods, Zig names, and GLSL functions. The tests check
  only that a line has some color. The repair needs corrected queries and exact tests.
- Syntax parity: Dockerfile, `jsonc`, and code inside Markdown and HTML have no colors.
- `tree-sitter-sequel` 0.3.13 adds about 11 MB to the program, which has 22.5 MB now. The
  slice "Update the dependencies" asks the user before it takes this version.
- `docs/language-services.md` names a wrong path for the vendored HCL query. The file is in
  `crates/kvim-syntax/queries/hcl/`.
- Gate for the first release: the status read lists every tracked file. Above 16 MiB of
  listing, or 8 MiB of paths while a filter exists, the tree shows no marks. A large file
  with a filter can pass the 8 MiB bound of the review. In the review, one submodule that
  passes a bound stops the complete capture. Remove these bounds with the streamed process
  output before a release.
- The guarded read already knows the changed files inside a submodule. The tree can mark
  them without a further process. Decide with the user in the Neovim parity plan.
- kvim shows a change inside a submodule also when `submodule.<name>.ignore` or
  `diff.ignoreSubmodules` hides it in plain Git (D-025).
- Neovim parity plan: the missing keys and features in `docs/neovim-parity.md`. Add these
  differences, which the comparison of operator ranges found:
  - Inside an automatic indent, `Ctrl-W` stops at the line start in Neovim, and `Backspace`
    removes one shift width. kvim deletes to the word on the line before, and one blank.
  - `Enter` in front of blanks removes them in Neovim.
  - `u` after `o` puts the cursor on the first non-blank character in Neovim.
  - A block yank reaches the system clipboard with a final line end in Neovim. kvim adds none.
    The read side must then still recognize its own text.
  - Visual Line `y` moves the cursor to column 0 in Neovim, unless it stood above the anchor.
  - `.` after `p` reads the clipboard again in Neovim. kvim uses the register.
  - Visual `$` selects the line break in Neovim, so `v$d` joins two lines.
  - `daw` on an empty line, `d2i"`, and `vi(` over several lines differ.
  - A block selection uses character columns. Neovim uses display columns, so rows with wide
    characters do not line up in kvim.
- Agent integration plan. The Maschine session relayed this rule of the user from
  2026-12-25: "It's also important that kvim does not reinvent things like how skills are
  loaded or how the core loop behaves or what tools do (kvim should not implement its own
  set of tools but just hook into the ones in maschine if necessary eg in file changes) so
  all improvements in Maschine will carry over cleanly." The draft in Maschine therefore
  lets kvim supply only the text of open files, the display, and the input. kvim depends
  only on the one library crate. A missing feature goes into Maschine. Confirm the rule
  with the user and record it in the ledger when the integration plan starts.
- Maschine as an embedding host needs the terminal rule of D-032: read `TerminalDamage`,
  call the repair, and draw again. Send it to the Maschine session.
- The plan of Maschine for the library is approved: `plans/049-host-library.md`, D-493,
  commit `012dcf74` in the Maschine repository. Nothing is built yet. Read its sections "What
  kvim must do" and "maschine beside a host" before the kvim integration plan.
- While the Maschine repository is private, a build of kvim with the default features fails
  for a person without access. This touches D-015 (feature on by default), so ask the user
  when the integration plan starts.
- After the integration with Maschine works, decide with the user if kvim and Maschine
  unify their patched or owned copies of outside crates. The same decision covers the
  duplicate language-server and Tree-sitter code, which D-015 accepts for now. kvim itself
  has no patched crate. The Maschine session relayed the user's words of 2026-12-25: "Maybe
  worth unifying this later but first we do an integration slice." Maschine records the
  same item in its `docs/follow-ups.md`.
- kvim and Maschine keep separate language servers for now, and each project improves its
  code from the gaps that a comparison finds. The Maschine session relayed the user's
  words of 2026-12-25: "Maybe we can make them more similar and improve both on the other
  implementation if we find gaps in either implementation". Send each new finding about
  Maschine to its session.
- Done in plan 002 ([`002-follow-mode.md`](002-follow-mode.md)): `Space gf` and the change marks of `docs/changes.md`. Before: follow mode (user idea of 2026-12-27): "a follow mode that follows and highlights code
  change as they come in". The user calls it independent of the Maschine integration, but
  entangled with it. It needs its own plan and a design that the user approves. The source
  of a change is any program: the file watcher reports it, and Maschine can later name the
  exact edit and its agent. It builds on the merge of outside changes and on slice 19.
  Proposals that the user did not confirm yet: a key pauses the mode, the view never moves
  while the user types, and the highlight stays until the user saw it.
  The mode can also show each change since the last commit, with the same highlights and
  keys, in place of the removed diff view (D-030). The user agreed to this direction.
- Known gap of slice 16c2: a finding set that arrives after an undo step began has no record
  for that step, so an undo of that step moves its findings by the replaced ranges only.
- Review `smallvec` 1.16 (D-011).
- Left from the slice "Make language processes robust": a file outside the workspace that the
  user opens by name (`:e`) has no language server. Neovim starts one for it. The headless
  hub fills a failed slot with `Cancelled`, which does not name the failure. The session
  totals `LSP_INPUT_BYTES_MAX`, `LSP_OUTPUT_BYTES_MAX`, `LSP_REQUESTS_MAX`, and
  `LSP_MESSAGES_MAX`, the envelope queue, and the shutdown and cleanup deadlines keep their
  values until the limits slice for servers.
- The library of Maschine needs the condition that kvim documents for an embedded editor:
  the host must not ignore `SIGCHLD`. Send it to the Maschine session.
