# Follow Mode

Status: Approved
Target workflow: agent-orchestration
Design: [`002-follow-mode-design.md`](002-follow-mode-design.md)

## User Requirements

- "a follow mode that follows and highlights code change as they come in".
- Any program is the source of a change. A host such as Maschine can name the edit and its agent.
- The mode shows each change since the last commit in the normal windows, in place of the diff view (D-030).
- An outside change merges with unsaved lines and is one undo step (D-020).

## Constraints

- `docs/decisions.md` and `docs/neovim-parity.md` are binding.
- The user approved the design on 2026-12-31 and took each recommended answer (D-045).
  `docs/changes.md` is the binding document.
- The plan runs on the branch `follow-mode`. Nobody pushes it without a request.
- Each limit has an anchor, or the design has no limit (D-022). The design holds the table.
- The event loop reads no file and runs no Git command.
- Each slice follows the verification economy of `AGENTS.md`.

## Non-Goals

- The Maschine integration itself. This plan ends at the facade call that a host uses.
- Large files and the follow of a growing file (D-026). The large-file plan owns them.
- Staging, commits, and every other Git write.
- A watcher for a file outside the workspace.

## Relevant Context

- `docs/files.md`: External Change Detection, Reload, and Workspace Watch.
- `docs/git.md`: Execution Policy and Refresh.
- `docs/windows.md`: Source Change Emphasis, Sign Column, and Theme.
- `docs/embedding.md`: the source-change emphasis of the facade.
- Code: `kvim-runtime/src/watch.rs`, `kvim-workspace/src/{request,file,git}.rs`,
  `kvim-tui/src/session/file_ops/reload.rs`, `kvim-tui/src/source_change_emphasis.rs`,
  and `kvim-tui/src/finding_moves.rs`.

## Slice Plan

### Foundations

- [x] Slice 1: Record the design and review the difference crate
  Goal: `docs/changes.md` holds the approved design as a binding document. `docs/decisions.md` records each answer of the user. The D-011 review decides between `imara-diff` and an own Myers difference.
  Acceptance: `files.md`, `git.md`, `windows.md`, `input-actions.md`, `settings.md`, and `embedding.md` link to the new document. No document describes the old reload rule as the target.
  Verification: `cargo nextest run -p kvim --test source_rules`, and the supply-chain check for a new crate.
  Depends on: the approval of the user
  Parallel: no - every later slice reads it
  Done. The review refused `imara-diff`, because it adds a second `hashbrown` version. `similar` 3.3.0 passed, and slice 2 adds it to the manifest.

- [x] Slice 2: Add the line difference and the three-way merge to `kvim-core`
  Goal: Pure functions return the hunks between two ropes and one edit transaction for them. A second function merges a base, the buffer, and the file, and names each conflict.
  Acceptance: A transaction turns the old text into the new text for every input. Lines compare without their line ending. The functions read no file and hold no clock.
  Verification: Unit tests with fixed cases, and one seeded random test that applies each transaction and compares the texts.
  Depends on: 1
  Parallel: yes - `kvim-core` only
  Done. `line_difference` and `merge_three_way` return hunks and one transaction. A line whose ending alone changed is in no hunk, and the transaction still changes its ending. The example `merge_outside_change.rs` shows both.

- [x] Slice 3: Name the changed files in a watch burst
  Goal: `WatchBatch` holds the set of changed files beside its directories. An ignored path enters neither set.
  Acceptance: A content change, a created file, and a renamed file each name their path. A lost event still marks the burst as incomplete. No new constant appears.
  Verification: The pure burst tests of `watch_tests.rs`, and one watcher test with a real directory.
  Depends on: 1
  Parallel: yes - `watch.rs` only
  Done. The burst types moved to `watch/burst.rs`, so `watch.rs` stays below 1,200 lines.

### Outside changes

- [x] Slice 4: Apply an outside change to a clean buffer as one undo step
  Goal: The reload check returns hunks and a transaction. The session applies them, so the undo history stays and `u` brings back the old text.
  Acceptance: The buffer keeps its generation and its history. Each window keeps its cursor and its first visible row. An obsolete result starts one new check. A file whose identity changed during the read gives no result. The language server gets the change as an ordinary edit.
  Verification: Workspace tests for the check, and session tests for undo, the views, and an obsolete result.
  Depends on: 2
  Parallel: no - the reload path
  Done. `ReloadTrigger::Refresh` carries a snapshot, and the worker returns `ReloadOutcome::Followed` or `Unsettled`. `:e` and `:e!` still replace the whole buffer.

- [x] Slice 5: Merge an outside change into a buffer with unsaved lines
  Goal: A buffer keeps the text of its last load or save. The check merges on a worker, and the session applies the outside part as one undo step (D-020).
  Acceptance: A change beside the unsaved lines applies, and the buffer stays modified. A conflict keeps the user's lines and is recorded. `:w` asks only with an open conflict (D-009). A restored buffer without a base keeps the present rule.
  Verification: Session tests for each case of the design section "A Dirty Buffer And An Outside Change".
  Depends on: 4
  Parallel: no - the reload path
  Done. `FileBuffer` keeps the base text, and `ReloadTrigger::Merge` returns `ReloadOutcome::Merged`. `FileBuffer::conflicts` records the conflicts, and slice 6 paints them and moves them with the edits of the user. An open conflict makes the checked save expect no file, so `:w` asks with the present question.

### Marks

- [x] Slice 6: Keep and paint the incoming highlights
  Goal: The unit `changes.rs` holds the ranges of a buffer and moves them with each edit. The renderer paints them with the incoming role and the conflict role.
  Acceptance: An outside change highlights its lines in every window of the buffer. A cursor move of the user onto a range ends it. An edit moves the ranges, and a deleted range ends. `ChangeSettings` in `EditorSettings` turns the layer off.
  Verification: Unit tests of the model, and render tests for the roles in a focused and an unfocused window.
  Depends on: 4
  Parallel: yes with 7 - `changes.rs`, the theme, and the renderer
  Done. `changes.rs` holds the runs of each buffer generation and moves them by the line splices of each edit.
  The role `SourceChangeEmphasis` became `Incoming`, and `Conflict` joined it. A conflict stays until its resolution.
  `ChangeSettings` holds the three settings. `changes.commit_marks` off starts no commit job.

- [x] Slice 7: Read the committed text and paint the commit marks
  Goal: A guarded `git cat-file` read returns the text of one path at `HEAD`. A worker job computes the difference to the buffer, and the number column shows it.
  Acceptance: The read runs no filter and passes the execution policy. One job runs and one waits for each buffer. A new `HEAD` starts a new read. An untracked file is added as a whole. A workspace without a repository shows no mark and no error.
  Verification: Git tests with a real repository, a session test for an obsolete job, and a render test for the three colors.
  Depends on: 2
  Parallel: yes with 6 - `git.rs` and the gutter
  Done. The status read adds `--branch`, so its snapshot names the commit of `HEAD`. `git cat-file --batch` reads `<commit>:./<path>`. One read and one difference run at a time for the whole editor, and a buffer whose state is stale waits as the next request. The `changes.commit_marks` setting waits for `ChangeSettings` of slice 6.

### Keys and the follow window

- [x] Slice 8: Add the keys that move between changes and show one change
  Goal: `]c`, `[c`, `Space gp`, and `Space gx` are actions of the registry with their keys.
  Acceptance: `]c` and `[c` visit incoming changes first and commit changes otherwise, and each visit marks the change as seen. The float shows the previous text and the source label. Which-key lists the group `Space g`.
  Verification: Session tests for each key with zero, one, and several changes, and the key table test.
  Depends on: 6, 7
  Parallel: no - the registry and the key table
  Done. The four commands join `CommandGroup::Buffer`, so `Space g` shows one group icon. A seen incoming range stops to paint and keeps its previous text, so `Space gp` still shows it after `]c` visited it. The steps do not wrap and record no jump, as `]d` does. Without a host the source label is empty, so the float shows no source row.

- [x] Slice 9: Add the change list
  Goal: `Space gc` opens a picker of the files with incoming or commit changes. A file without a buffer enters the list by its path alone.
  Acceptance: Incoming files come first, newest first. The row shows the Git mark and the source label. The preview shows the file at its first change. `]c` after the last change of a buffer names the next file, and a second `]c` opens it.
  Verification: Picker tests for the order and the rows, and a session test for the step into the next file.
  Depends on: 3, 8
  Parallel: no - `pickers.rs`
  Done. The change list is a fourth picker kind. A loaded file leaves the incoming part once the user saw its changes. A file without a buffer previews and opens at its first line, because the loop reads no file to find its change. `[c` before the first change names the previous file in the same way. The step into another file records a jump. The list does not show a deleted file as deleted yet: a burst names no kind for each file, and Git reports a deletion as a change.

- [x] Slice 10: Add the follow window
  Goal: `Space gf` makes the focused window follow the newest incoming change, with the pause rule and the preview buffer of the design.
  Acceptance: No other window moves. The follow window does not move during Insert mode, a pending key, or a question. A cursor move or an edit of the user pauses it, and `Space gf` resumes. A followed file replaces an untouched preview buffer. The winbar shows the state and the count.
  Verification: Session tests for each rule with two windows, and a terminal run with a script that writes files.
  Depends on: 9
  Parallel: no - the session
  Done. `session/follow.rs` holds the model, and `session/glue/follow.rs` moves the window. The winbar moved to `buffer_view/winbar.rs`.
  An outside change of the active buffer already ends a waiting operator, so only a pending key, a prompt, or a question holds the move.
  A file that follow opens lands on its first line, because the loop reads no file to find its change.
  A temporary file of an atomic write, such as the one of `sed -i`, leaves the change list and the count. The watch burst tells it by the event kinds: a path that a burst created and that a burst then removed or renamed away is gone, and the rename target is the changed file. macOS names no side of a rename, so there a rename counts as the leave of a file only when the same burst created it.
  Slice 13 closed the last gap: follow skips a file that its burst shows gone. On 2026-12-31 the user chose that a new file moves the window; a temporary file can open for a moment.

### Host and closeout

- [x] Slice 11: Give a host the call that names a change
  Goal: `WorktreeEditor::report_source_change` takes a path, a source label, and optional ranges. `kvim-embed` exposes the follow state and the actions. `emphasize_source_change` and its clear call end.
  Acceptance: The call checks the file at once and labels the incoming change. Ranges that do not fit the text leave the computed hunks. The example `source_change_emphasis.rs` becomes an example of the new call. The external consumers build.
  Verification: Embed tests, the doctest, the example, and `scripts/check-external-consumer.sh --local-source`.
  Depends on: 10
  Parallel: no - the public interface
  Done. `report_source_change` acts as a burst that names one file, and the next outside change takes the label.
  The emphasis state of `kvim-tui` is gone. The example is `report_source_change.rs` now.

- [x] Slice 12: Bring back the previous text of one change
  Goal: `Space gu` replaces the lines of the change under the cursor with their previous text, as one undo step. On a conflict it takes the lines of the file.
  Acceptance: The key works for an incoming change, a commit change, and a conflict. `u` undoes it. A change whose base is gone reports that fact and changes nothing.
  Verification: Session tests for the three kinds and for undo.
  Depends on: 8
  Parallel: yes with 11 - the session keys only
  Done. `session/glue/change_restore.rs` builds one line replacement, so one `u` undoes it. The replaced range ends, and so does a conflict.
  An untracked file has no committed text, so `Space gu` changes nothing there. Commit marks of an older revision wait for the next comparison.

- [x] Slice 13: Close the plan
  Goal: Every deferred check runs once, on Linux and on macOS. The throwaway tests go, and the documents state the final behavior.
  Acceptance: The workspace tests, the doctests, the examples, Clippy, the feature matrix, the MSRV build, the documentation build, and the Nix checks pass. The Open Items of plan 001 for D-020, the lost undo history, and follow mode are closed there.
  Verification: The commands of the closeout slice of plan 001.
  Depends on: 1 to 12
  Parallel: no
  Done on Linux. Every check passed once: format, Clippy, tests, doctests, examples, the feature matrix, documentation, MSRV, consumers, release build, Nix build, and `cargo deny check`.
  The format check and the documentation build needed one fix each. The test review found no throwaway test.
  The user runs the macOS chain, including the watcher tests (see Open Items).

## Risks And Questions

- The user answered the twelve questions of the design with the recommended answers (D-045). No question is open.
- Slice 2 adds `similar` to `[workspace.dependencies]` and runs `cargo deny check`.
- Slices 4 and 5 change the reload path, which protects unsaved work. They get the most careful review.
- The watcher tests depend on the platform, so slice 13 runs them on macOS.

## Handoff Notes

- Work from top to bottom. Slices 2 and 3 can run beside each other, and so can 6 and 7, and 11 and 12.
- A slice that grows above about 300 changed lines is split before the work continues.
- `changes.rs` and `session/follow.rs` are new files, so the session files do not grow past the size rule (D-044).
- Each new document sentence has 25 words at most. `source_rules` checks it.

## Open Items / Follow-ups

- The user runs the macOS chain after this plan closes, including the watcher tests.
- A temporary file that one burst created alone can open in the follow window for a moment. The next burst shows it gone, and the window returns. The user chose this over a new file that moves no window (2026-12-31).
- The follow of a growing large file belongs to the large-file plan (D-026).
- The Maschine integration calls `report_source_change`. Its own plan follows this one and the large files (D-031).
