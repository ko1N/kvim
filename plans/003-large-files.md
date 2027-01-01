# Large Files And The Remaining Limits

Status: Approved
Target workflow: agent-orchestration
Design: [`003-large-files-design.md`](003-large-files-design.md)

## User Requirements

- "I think we should also have large file support as a close follow up similar to sublime" (D-026).
- "for very large files we should not load the complete file but rather stream it (mem mapped file maybe) like sublime did."
- "We should handle much bigger datasets with sublimes streaming approach": no size cap; the disk bounds the size.
- One threshold: a file below it loads completely with Tree-sitter colors; a file above it streams with `syntect` colors.
- The threshold has an anchor in the real world (D-022). The user chose 20 MiB (D-046).
- Lists load more rows while the user scrolls. Recovery and undo files store only changes.

## Constraints

- `docs/decisions.md` and `docs/neovim-parity.md` are binding.
- The user approved the design on 2026-12-31 and took each recommended answer (D-046).
  `docs/large-files.md` is the binding document.
- The plan runs on the branch `large-files`. Nobody pushes it without a request.
- Each limit has an anchor, or the design has no limit (D-022). The design holds the table.
- The event loop reads no file and scans no text that is not resident.
- kvim maps no file into memory. Each file read is a plain positioned read on a worker (D-026).
- Follow mode keeps working: incoming highlights, merge, commit marks, and the change list of `docs/changes.md`.
- Each slice follows the verification economy of `AGENTS.md`.

## Non-Goals

- A language server, a formatter, a merge, or commit marks for a large file.
- Files that are not UTF-8, compressed files, and a hex view.
- A save in place that writes only changed pages (D-046).
- Syntax files for the ten languages without a `syntect` syntax.
- The Maschine integration (D-031).

## Relevant Context

- `docs/text-model.md`: Text Storage, Undo And Redo, Size Limits.
- `docs/files.md`: Opening A File, Saving, External Change Detection, Persistent Undo Files, Unsaved-Edit Recovery, Picker Bounds.
- `docs/responsiveness.md`: Buffer Search, Waiting For Slow Work. `docs/changes.md`: the reload path.
- `docs/language-services.md`: Syntax Highlighting, Analysis Limits, The Document Synchronization.
- `plans/001-limit-decisions.md`: Temporary values. `plans/001-audit-fixes.md`: Open Items, gate G-1.
- Code: `kvim-core/src/{buffer,history,transaction}.rs`, `kvim-workspace/src/{file,open,recovery,undo_file,picker,ripgrep,walk}.rs`,
  `kvim-syntax/src/highlight.rs`, `kvim-language/src/editor/`, `kvim-tui/src/session/{held_input,waiting,search,pickers}.rs`,
  `kvim-lsp/src/diagnostics.rs`, `kvim-runtime/src/lib.rs`.

## Slice Plan

### Foundations

- [x] Slice 1: Record the design and decide `syntect`
  Goal: `docs/large-files.md` holds the approved design as a binding document. `docs/decisions.md` records each answer. The D-011 review of `syntect` ends with the user's answers 6 to 8.
  Acceptance: `responsiveness.md`, `language-services.md`, `changes.md`, `settings.md`, and `embedding.md` link to the new sections. The threshold constant names its anchor.
  Verification: `cargo nextest run -p kvim --test source_rules`, and the supply-chain check when a crate enters the manifest.
  Depends on: the approval of the user
  Parallel: no - every later slice reads it
  Done. D-046 records the twelve answers, and D-026 names 20 MiB. Nine documents link to `docs/large-files.md`.
  `syntect` 5.3.0 passed the review with one exception for `bincode` 1.3.3. Slice 17 adds the crate, the exception in `deny.toml`, and the ledger row together, because `cargo deny` refuses an exception that matches no crate.

- [x] Slice 2: Make the text reads of `kvim-core` fallible
  Goal: Each read of buffer text returns a result with the typed value `NotResident`. The rope storage gets pinned ranges, and a read outside them fails on the loop side.
  Acceptance: A snapshot with a blocking source never fails. The transaction and history code is unchanged. No behavior changes while every range is pinned.
  Verification: `cargo check -p kvim-core` and the new unit tests of the pinned ranges.
  Depends on: 1
  Parallel: no - the interface of every reader
  Done. `NotResident` and `TextRead` are the read result. `TextBuffer::pin_lines` pins line ranges with one page on each side.
  A conversion of the rope never fails, because the rope converts from its tree. `Display` still writes the whole text.

- [x] Slice 3: Pass the read result through `kvim-editor` and the readers of `kvim-tui` and `kvim-language`
  Goal: Motions, operators, text objects, search, the renderer, and the language glue return `NotResident` instead of reading far text.
  Acceptance: Every function stays pure. The workspace builds. This slice is split by crate when it passes 300 changed lines.
  Verification: `cargo check` of the highest consumer, and the changed unit tests.
  Depends on: 2
  Parallel: yes by crate after the `kvim-editor` part
  Done, in one commit for each crate. `EditingState::apply` and each other reader of `kvim-editor` return `TextRead`.
  An action of the session that no worker serves yet ends with one report, and a frame ends at a window whose text is not resident.
  A memory editor of `kvim-embed` pins no line, so its reads cannot fail.

- [x] Slice 4: Run a command that needs far text on a worker
  Goal: The session runs a command on a copy. With `NotResident` it holds the input and runs the same command on a worker over a snapshot. `Ctrl-C` stops it.
  Acceptance: A pair jump, a text object, a counted motion, and `n` over far text leave the loop (gate G-1). The result applies only to the same revision. The wait notice names the command. No command applies twice.
  Verification: Session tests for each command with a far target, for `Ctrl-C`, and for held input; one seeded random session run.
  Depends on: 3
  Parallel: no - the session
  Done. `session/residency.rs` holds the command as a value and the one far run, and `FAR_COMMAND_SLOT` is its slot.
  A command of the focused window runs on pinned copies, and a text that the windows show completely needs no copy.
  Gate G-1 is met: the pair jump, the text object, the counted motion, `/`, and `n` leave the loop. The frame marks a bracket pair inside the resident text only.
  The text of a loaded buffer holds no pin between commands. So a change that the session builds itself still reads in place: a paste after its clipboard read, a format answer, a restored change, and the end of an Insert session.
  A result for a changed state runs the command once more (`FAR_COMMAND_RUNS_MAX`).

- [x] Slice 5: Replace the file bound by the threshold
  Goal: `files.large_file_bytes` replaces `files.max_file_bytes`. `BufferBytesMax` ends. Each value that followed the file bound follows the threshold. A whole file up to the threshold loads with progress.
  Acceptance: A file below the threshold opens, edits, and saves. A file above it is still refused with the present message, until slice 11. The relation test covers each derived value.
  Verification: The changed tests of `kvim-settings`, `kvim-core`, and `kvim-workspace`; `source_rules`.
  Depends on: 4
  Parallel: no - constants across crates
  Done. `LARGE_FILE_BYTES` is 20 MiB, and `files.large_file_bytes` holds the realized threshold.
  `BufferBytesMax`, `LoadError`, and `EditError::TooLarge` are gone, and `TextBuffer::from_text` takes the text alone.
  One command adds at most `ADDED_TEXT_BYTES_MAX` to a buffer, which is the register bound.
  `LSP_DOCUMENT_BYTES_MAX`, `FORMATTER_OUTPUT_BYTES_MAX`, and `IGNORE_FILE_BYTES_MAX` are the threshold, and `UNDO_FILE_BYTES_MAX` is twice it until slice 7.
  The worker reads a whole file in pages, and the notice of an open shows the percent (`LoadProgress`).
  `MemoryEditorError::Text` is gone already, because its source type ended. Slice 24 still owns the other facade changes.

- [x] Slice 6: Store only changes in the recovery record
  Goal: The record holds the baseline and an appended log of transactions. A restart replays the log.
  Acceptance: One edit of a 20 MiB file appends its change, not the text. A damaged tail keeps the changes before it. Old records are still listed and never deleted.
  Verification: Recovery tests for append, replay, a damaged tail, and a changed baseline.
  Depends on: 5
  Parallel: yes with 7 - `recovery.rs`
  Done. Version 3 records start with the text of the first checkpoint and append one entry for each later change, with its replaced text.
  So a whole file restores for each status (D-012, D-046 amendment). The worker finds the change from the common start and end of two snapshots.
  `files.recovery_max_bytes`, `RECOVERY_BYTES_MAX`, and `RECOVERY_RECORD_BYTES_MAX` end. Slice 15 adds the large-file log without start text and its merge.

- [x] Slice 7: Store only changes in the undo file
  Goal: The undo file holds the hash of the saved text and a chain of changes with both texts. The three `UNDO_FILE_*` values end.
  Acceptance: Undo after a restart reaches each kept step. The chain keeps the newest steps inside the text bound. A file of the old version is ignored.
  Verification: Undo file tests for the walk, the bound, and each invalidation rule.
  Depends on: 5
  Parallel: yes with 6 - `undo_file.rs`
  Done. Format version 2 holds the content hash and the steps, each with both texts and an FNV-1a checksum.
  `TextBuffer::applied_steps` reads the steps and `TextBuffer::with_history` walks them back from the saved text.
  The read bound is the header and `T`; a step with its framing counts against `T`. The diagnostics row shows the undo steps.

### The paged storage

- [x] Slice 8: Add the piece tree and the page index to `kvim-core`
  Goal: The paged storage answers every read and applies every transaction, with undo and redo. It reads page text through `PageSource`.
  Acceptance: Each position conversion agrees with a rope of the same text. An edit shares the unchanged nodes. A page that splits a character or a `\r\n` pair reads correctly.
  Verification: Unit tests, and one seeded random test that applies equal edits to both storages and compares them (`simulation-testing`).
  Depends on: 2
  Parallel: yes with 3 to 7 - new files of `kvim-core`
  Done. `PagedText` is the paged storage, beside `TextBuffer`. Slices 11 and 12 put it behind the buffer interface.
  It keeps no line splices, no text splices, and no open undo step. Slice 12 adds them.
  An edit at the end of a running load returns `PagedEditError::LoadingEnd`, and the session waits for the load.
  A line read scans one page. `tests/paged_simulation.rs` is the seeded test.

- [x] Slice 9: Add the index pass, the page reads, and the page cache to `kvim-workspace`
  Goal: A worker builds the index in order and reports batches. A page service reads, checks the checksum and the identity, and keeps a cache of the threshold size.
  Acceptance: Each read is a positioned read. A short read, a failed checksum, and a changed identity give typed results. A pinned page never leaves the cache. `Ctrl-C` and a closed buffer stop the pass.
  Verification: Workspace tests with real files, including a file that shrinks and one that changes in place during the pass.
  Depends on: 8
  Parallel: yes with 10 - new unit `paged/`
  Done. `IndexRequest` is the pass, `PageRequest` is the read, and `ResidentPages` is the cache and the source of the loop.
  `WorkerPages` is the source of a worker. The checksum is the FNV-1a hash of `hash.rs`, so no crate enters.
  `PAGE_CACHE_BYTES` holds 20 MiB. Slice 5 points it at the threshold constant.
  The tests are `tests/paged.rs`, because the unit tests of this crate wait for slice 3.

- [x] Slice 10: Keep the page index for the next open
  Goal: The index is written to the state directory and validated by the file identity and one checksum.
  Acceptance: A second open of an unchanged file reads no page for the index. A changed file ignores the stored index. The file has mode 0600.
  Verification: Workspace tests for a hit, a changed file, and a damaged index file.
  Depends on: 9
  Parallel: yes - one new file
  Done. `write_page_index` and `read_page_index` keep the index below `kvim/page-index` of the state directory.
  A hit costs one read of the last page for its checksum, and no index pass. Slice 11 calls both from the file lane.

- [x] Slice 11: Open and show a large file
  Goal: A file above the threshold opens with the paged storage. The view shows at once, the buffer grows with the index, and the winbar shows the progress.
  Acceptance: Every motion and search works in the loaded part. `G` waits for the load with the notice, and `Ctrl-C` stops it. Each window pins its pages before its view changes. No frame reads a file. The opening notice names the features that are off.
  Verification: Session tests with a page source of the test, and one terminal run with a file of 10 GiB.
  Depends on: 4, 9
  Parallel: no - the session
  Done. `TextBuffer::paged` puts `PagedText` behind the buffer interface. `session/large_file.rs` owns the files, the loads, and the pages.
  The index pass runs in parts: `IndexRequest::run_chunk` reads one batch, and the loop starts the next part.
  A read of the last loaded line waits for the load. A far command brings the pages of its view, and `PinJob` reads every other view.
  Each page keeps a line table, so a line read costs no scan of the page.
  The terminal run: 10.9 GiB show at once and load in 12 seconds with 14 MiB of memory. `G`, `:N`, and a search wait and arrive.
  A large buffer has no save, no recovery record, no undo file, and no reload yet. Slices 14 to 16 add them.

- [x] Slice 12: Edit a large file
  Goal: Transactions, undo, redo, registers, and dot-repeat work on the paged storage. Until this slice a large file is read-only.
  Acceptance: An edit before the end of the load keeps working while the buffer grows. A delete above the threshold works and fills no register, with a message. The change marks move with the edits.
  Verification: Session tests for edits during the load, for undo, and for the register rule.
  Depends on: 11
  Parallel: no - the session
  Done. `paged_edit.rs` holds the undo steps, the open step, the line and text splices, and the draft of a compound command.
  A seeded test applies equal edits to a rope buffer and a large buffer and compares each splice and each history move.
  An edit at the loaded end returns `EditError::LoadingEnd`, and the command waits for the load as `G` does.
  A text above the register limit gives a mark and no register value. The delete works, and a message says so.
  A large buffer reports no lone carriage return: the list of positions does not fit a large file, and no protocol reads one.
  A buffer whose load ended early is read-only.

- [x] Slice 13: Draw and measure long lines by their visible part
  Goal: A window keeps its horizontal place as a character. The renderer and the line input measure only what they draw.
  Acceptance: A line of 1 GiB scrolls sideways and edits without a read of the complete line. The row scan and the line input cost no longer depend on the line length.
  Verification: Render tests and unit tests of the line input; one test with a page source that counts its reads.
  Depends on: 11
  Parallel: yes with 12 - the renderer
  Done. `LONG_LINE_CHARS` (65,535) splits short and long lines. `TextBuffer::line_part` reads the columns of one line.
  `ShownLine` of `kvim-tui` is the row of the renderer, the cursor cell, and the pointer. A search marks the visible part.
  `VisibleText` adds the visible columns to the pins. `PagedText::read_around` reads the start, the columns, and the end of a long line.
  The cluster steps of `grapheme.rs` read 32 characters beyond the clusters they pass, so `h`, `l`, `x`, and typing stay local.
  `LineInput` walks back from the cursor and measures no other cell.
  A long line shows no colors and no diagnostic underline. `kvim-embed` still reads whole lines; slice 24 owns the host.
  The tests use lines of 4 MiB with counting page sources. No terminal run with a line of 1 GiB took place.

- [x] Slice 14: Save a large file
  Goal: The file lane streams the pieces into a staged file, renames it, and returns the new index. The buffer then holds one piece.
  Acceptance: The old file is complete until the rename. A full disk and `Ctrl-C` remove the staged file. Undo across the save works while the old file stays open. The write in place uses the staged copy. Linux uses `copy_file_range` with a plain copy as the fallback.
  Verification: Workspace tests for each outcome, and a session test for undo after a save.
  Depends on: 12
  Parallel: no - the save path
  Done. `paged/save.rs` streams the pieces, and `file/large.rs` is the content of a save and the write in place.
  `PagedText::replace_file` makes the text one piece over the new file. `paged_files.rs` keeps the index and the source of each older file.
  A text state names one file, so no piece names its file. `LargeAccess` of the session holds the open files by their number.
  A write in place ends the undo history, because it replaces the bytes that the older steps name.
  `Ctrl-C` stops the stream in front of the rename (`SaveError::Stopped`). The free-space check is `fstatvfs` in front of the write.
  No test fills a disk: the stopped save and the shortened file cover the removal of the staged file.
  The save writes the undo file of slice 15: the worker captures the steps in front of the save, and the hash of the page checksums names the content.
  An open that ends the load reads the undo file on the file lane. A longer load reads it in the job of its last part.
  A save sets the recovery baseline and its text to the new file. A text that reads an older file than its baseline keeps no record.

- [x] Slice 15: Recover and persist the changes of a large file
  Goal: The change store is the recovery log. The undo file keeps the steps whose texts fit.
  Acceptance: A stopped kvim restores every change of a large file. The baseline is the identity and the index checksum. A step above the bound stays in memory only.
  Verification: Recovery and undo file tests for the paged storage.
  Depends on: 6, 7, 12
  Parallel: yes with 14
  Done. The baseline `Large` holds the size, the file number, and the checksum of the first page, because the open reads only that page.
  `PagedText::changed_since` finds a change from the shared pieces, and the record appends it with both texts at a character position.
  `replay_large_changes` replays the log on a worker after the load. A change over other text keeps the user's lines as a `Conflict` range.
  A gone file or an early end of the load refuses Restore with `BaselineChanged`, and the record stays.
  `UndoRecord::capture_large`, `encode_for`, and `restore_large` keep the steps that fit `T`. Slice 14 writes and reads them at the save and the open.

- [x] Slice 16: Handle an outside change of a large file
  Goal: Growth continues the index and marks the new lines as incoming. Every other change follows the table of the design.
  Acceptance: Follow mode jumps to new lines of a growing log. A replaced file reloads a clean buffer and keeps each view line. A shortened file gives no wrong text and no signal. A changed page under unsaved changes makes the buffer read-only.
  Verification: Session tests for the four rows of the table, and one terminal run with a script that appends, shortens, and replaces a file.
  Depends on: 12
  Parallel: no - the reload path
  Done. `ReloadTrigger::Large` carries a `LargeCheck`, and `LargeCheck::classify` names the change without a read of text.
  `ReloadOutcome::Grown` starts the index pass again, and its end records the new lines as one incoming hunk.
  `ReloadOutcome::Untrusted` is a change in place under unsaved changes, and each shorter file: the mark and a read-only buffer.
  A clean buffer whose file was replaced or changed in place loads the new file, and `:e!` reads a large file again.
  An edit at the end of a complete load keeps the tail open, so a growth continues the text of a buffer with changes.
  Follow reaches a new line that is not resident through the command of `G`, in the focused window only.
  The reload marks no change range, because no line difference of a large file exists.
  A reload of a file that still loads clamps a view behind the loaded part to its end, so that view loses its line.
  The terminal run: a 32 MiB file grew, was replaced, and was shortened under a view of its end, then `:e!` and `:w` ran.
  It found two faults, which have tests now: a grown last page read its cached bytes, and a reloaded view kept a line behind the text.

### Colors and language services

- [x] Slice 17: Add the `syntect` engine to `kvim-syntax`
  Goal: A feature that is off by default adds the engine. The manifest, `deny.toml`, and the dependency ledger gain `syntect` with its license note. It parses lines from a kept state and returns `SyntaxRole` spans.
  Acceptance: The scope table gives each role. A line above 65,535 characters returns no span and a fresh state. The no-grammar, `grammar-rust`, and `all-grammars` builds pass with and without the feature.
  Verification: Unit tests of the scope table and the states; the feature builds; `cargo deny check` with the one exception for `bincode` 1.3.3 (D-046).
  Depends on: 1
  Parallel: yes with 8 to 16 - `kvim-syntax` only
  Done. `LineSyntaxes` and `LineSyntax::color_line` live in `line_engine.rs`, and the scope table in `scope_role.rs`. The syntaxes scope `let` and `u32` alike as `storage.type`, so a short list of declaration words takes the keyword role.

- [x] Slice 18: Apply the engine rule
  Goal: `kvim-language` colors a large file, and a whole file whose first analysis is late, with `syntect` jobs for the visible lines.
  Acceptance: One job runs and one waits for each buffer. A kept state exists for each page that a job passed. A jump into the middle starts one screen above the view. Tree-sitter colors replace the others when its analysis arrives.
  Verification: Language tests for the rule and the states, and a render test for a large file.
  Depends on: 11, 17
  Parallel: no - the analysis path
  Done. `ColorFacts::engine` is the rule, and `LineColorRequest` with `LineStates` is the job in `kvim-language/src/line_colors.rs`.
  `session/line_colors.rs` builds the job, and it runs as `LargeJob::Colors` in its own slot. The waiting job is the newest view.
  A near state lies in the page of the view start or the page before it. An edit keeps the states in front of its first line.
  `engine-syntect` is a feature of `kvim-language`, `kvim-tui`, and `kvim-embed`. The `kvim` binary enables it. `files.large_file_colors` turns it off.
  A whole file above the threshold after edits drops its tree and takes the line engine. A large file that shrinks keeps the line engine.
  A language without an adapter gets no colors, because only an adapter selects a language.
  `syntect` is quadratic in the length of one word, so a long word without a space parses slowly. The cancel check runs per line.

- [x] Slice 19: Turn off the services that need the whole text
  Goal: A large file gets no language server, no formatter, and no commit marks. A whole file keeps them up to the threshold.
  Acceptance: Each refusal is typed and shows one message. `LSP_DOCUMENT_BYTES_MAX` follows the threshold. A formatter run and a server open build their text on a worker.
  Verification: Language and session tests for each refusal and for a file just below the threshold.
  Depends on: 11
  Parallel: yes with 18
  Done. `whole_text_service` applies the present-size rule, and `LargeTextRefusal` is its typed refusal.
  The session unit `whole_text.rs` keeps the buffers above the threshold, so each crossing shows one message.
  A growth closes the server document, and a shrink starts the servers and opens it again.
  `DocumentText` carries a snapshot, and a blocking thread builds it. `ProcessInput` builds the input of a formatter run.
  A large buffer within the threshold reads its pages through `LargeAccess::worker_copy`, and its commit difference reads them into a rope.
  A save above the threshold skips the formatter without a message, because the crossing message already names it.
  The merge rule turns a merge into a compare. The reload of a large buffer stays with slice 16.
  Slice 18 can use `whole_text_service` for the analysis gate, which this slice leaves on `is_large()`.

- [x] Slice 20: Restrict the highlight query walk to the visible lines
  Goal: An analysis of a whole file walks the highlight query over the lines that the windows show.
  Acceptance: An edit in a file near the threshold costs no walk of the complete tree. The spans of the visible lines are equal to a complete walk.
  Verification: A test that compares both walks for each bundled grammar.
  Depends on: 5
  Parallel: yes - `kvim-syntax` and `kvim-language`
  Done. `highlight_tree_lines` walks one line range, `AnalysisInput::showing` and `Analysis::showing` carry the lines, and the session walks its windows with one screen on each side.
  A scroll past the walked lines sends a walk of the kept tree without a parse. The session wiring in `kvim-tui` was needed for the goal.

### Lists and floats

- [x] Slice 21: Stream the output of a process
  Goal: A process request can return its output in parts, and the reader waits while the consumer holds enough.
  Acceptance: The Git status read and the search have no output bound. A closed picker ends its process. Nothing is dropped.
  Verification: Runtime tests with a process that writes more than the pipe holds.
  Depends on: 1
  Parallel: yes - `kvim-runtime`

- [x] Slice 22: Load more rows while the user scrolls
  Goal: The search picker, the file picker, and the selector hold the rows that the user reached. The four candidate bounds end.
  Acceptance: A search with 100,000 matches scrolls to its last row. The file walk ranks every file of the workspace. The "first part" mark goes away.
  Verification: Picker tests for the scroll, the rank, and a closed picker.
  Depends on: 21
  Parallel: no - `pickers.rs`

- [x] Slice 23: Let the language float scroll
  Goal: The float keeps the complete answer and scrolls. The `FLOAT_*` and `MARKUP_*` bounds end, except the nesting depth.
  Acceptance: A long hover answer shows every line. The note row for a clipped answer goes away.
  Verification: Float tests for a long answer and for the scroll keys.
  Depends on: 1
  Parallel: yes - the float

### Host and closeout

- [x] Slice 24: Give a host the large-file state
  Goal: `kvim-embed` reports the storage and the load state of a buffer and reads a range. `max_file_bytes` and `TooLarge` end, with a migration note.
  Acceptance: A call that needs the whole text of a large file returns a typed refusal. `report_source_change` works for a large file. One example shows the workflow. The external consumers build.
  Verification: Embed tests, the doctest, the example, and `scripts/check-external-consumer.sh --local-source`.
  Depends on: 16, 19
  Parallel: no - the public interface
  Done. `WorktreeEditor::buffer_text_state` reports `BufferStorage`, `BufferLoad`, the size, `WholeTextServices`, and the percent of a streamed save.
  `request_buffer_text` and `take_buffer_text` read a line range or the whole text. A large buffer reads on a worker, in the slot of the page reads.
  The whole text above the threshold is `BufferTextRefusal::Large`, and a range above it is `BufferTextOutcome::TooLong`.
  `SourceChangeResult::Reloaded` names a replaced large file. A reported growth takes the label, and the ranges of the host are ignored.
  `OpenError::TooLarge` is gone: a whole read returns `LoadRefusal::Large`. A whole buffer whose file grew above the threshold opens it again or reports a conflict.
  The memory editor reads the visible columns of a long line. The example is `large_file.rs`, and the worktree consumer reads a line.
  The percent of a whole-file open stays in the wait notice, because no buffer exists before the open ends.

- [ ] Slice 25: Close the plan
  Goal: Every deferred check runs once, on Linux and on macOS. The throwaway tests go, and the documents state the final behavior.
  Acceptance: The workspace tests, the doctests, the examples, Clippy, the feature matrix with the `syntect` feature, the MSRV build, the documentation build, and the Nix checks pass. `limit_anchors.txt` holds no temporary value of this plan. The Open Items of plan 001 for the limits, G-1, and the large files are closed there.
  Verification: The commands of the closeout slice of plan 001, and `cargo deny check`.
  Depends on: 1 to 24
  Parallel: no

## Risks And Questions

- The user answered the twelve questions of the design with the recommended answers (D-046). No question is open.
- Slices 2 to 4 change how every command reads text. They get the most careful review, before any paged code exists.
- Slice 8 is the correctness core. Its random test compares both storages.
- `syntect` 5.3.0 needs the exception for `bincode` 1.3.3. Slice 17 adds it.
- Slices 14 and 16 touch the paths that protect unsaved work.
- The terminal runs with files of many GiB need disk space on the test machine. No test of the suite creates such a file.

## Handoff Notes

- Work from top to bottom. Slices 6 and 7, 9 and 10, 12 and 13, and 17 beside 8 to 16 can run in parallel.
- A slice that grows above about 300 changed lines is split before the work continues. Slice 3 will split.
- New units keep the files small (D-044): `paged/` in `kvim-workspace`, and `session/residency.rs` and `session/large_file.rs`.
- Each new document sentence has 25 words at most. `source_rules` checks it.
- The benchmarks of the design round were throwaway code in `/tmp`. A slice that needs a number measures again.

## Open Items / Follow-ups

- The macOS chain after the closeout, with the watcher tests for a growing file.
- Syntax files for the ten languages without one (D-046).
- A `syntect` release without `bincode` removes the exception in `deny.toml`.
