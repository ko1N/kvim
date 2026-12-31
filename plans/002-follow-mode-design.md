# Follow Mode Design

Status: Draft, pending the user's answers to the open questions
Design lead: Fable (D-031)
Slice plan: [`002-follow-mode.md`](002-follow-mode.md)

## Source

The user asked for "a follow mode that follows and highlights code change as they come
in". The mode is independent of the Maschine integration, but entangled with it. Any
program is the source of a change, and the file watcher reports it. Maschine can later
name the exact edit and its agent. The mode also shows each change since the last commit
in the normal windows, in place of the removed diff view (D-030).

## Terms

- An **outside change** is a change of a file that a program other than this kvim wrote.
- An **incoming change** is an outside change that the user did not see yet.
- A **commit change** is a difference between a buffer and its committed text.
- The **follow window** is the one window whose view follows incoming changes.
- A **change** in the keys below is one contiguous range of added, changed, or deleted lines.

## User Stories

1. An agent edits files while I read. I turn follow on, and one window shows each edit as it arrives.
2. I type in one split. The other split follows the agent. My view and my cursor never move.
3. I come back after a long agent run. Every line that changed since I looked is still highlighted.
4. I step through the incoming changes with one key pair, across files, and each step marks one change as seen.
5. An agent changes a file that holds my unsaved lines. Both versions merge, and `u` undoes the outside change.
6. I want to see what differs from the last commit, in the normal window, with the same marks and keys.
7. I see a change that I do not want. One key brings back the committed lines.
8. As a host (Maschine), I name the edit and the agent, and kvim shows that name with the change.

## What Other Editors Do

| Editor | Behavior | What kvim takes |
|---|---|---|
| Zed, agent follow | One pane follows the agent across files. Any navigation of the user in that pane ends the follow. Agent edits stay as hunks that the user keeps or rejects. | The follow window, the pause by a user action, and the revert of one change. |
| VS Code | A clean file reloads silently. A dirty file gives a conflict at the save. The gutter shows bars for the changes since the commit. Agent edits get an inline highlight with keep and undo. | The gutter marks against the commit, and the two layers: commit marks and incoming highlights. |
| Neovim, `autoread` | It checks only at a focus event or `:checktime`. A dirty buffer gets the question W12. It highlights nothing. `gitsigns.nvim` adds signs, `]c`, `[c`, and a hunk preview. | The keys `]c` and `[c`, and the preview float. kvim merges instead of asking (D-020). |
| `tail -f`, `less +F` | The view stays at the end of one growing file. In `less`, `Ctrl-C` pauses and `F` resumes. | One key pauses and resumes. The large-file plan adds the follow of a growing file. |

No listed editor keeps a highlight until the user saw the change. That part is new.

## Behavior

### Two Layers Of Marks

kvim keeps two kinds of marks for a buffer. Both live in the normal windows.

- **Commit marks.** The number column of a changed line takes a change color: added, changed, or deleted.
  A deletion colors the number of the line after it. The marks compare the buffer with the committed text.
  So they include the user's own edits, as the signs of `gitsigns.nvim` do.
- **Incoming highlights.** The lines of an incoming change take a background color, as source-change emphasis does today.
  The background keeps the syntax colors and the diagnostic colors.

The sign column stays with the diagnostics, so no mark moves the text sideways.
The marks exist without the follow window. Follow mode only adds the moving view.

### What Is Followed

- **A loaded buffer.** Each outside change applies as today, and its changed lines become incoming highlights.
- **A file of the workspace that no buffer holds.** kvim records the path in the change list and reads nothing.
  The file loads when the follow window or the user visits it.
- **Not followed:** a path that the ignore rules of the watcher or of Git name, a deleted file, a file that is no text, and a file above the size limit.
  The change list shows a deleted file as deleted.
- **A file outside the workspace.** No watcher observes it (D-027). Its buffer gets highlights at the next check, and no view follows it.

### The Follow Window

`Space gf` turns follow on for the focused window and off again. One window follows at a time.
The winbar of that window shows `follow`, or `follow paused`, and the count of incoming changes.

While follow is on, each burst of the watcher moves the follow window to the newest incoming change.
The window opens the file when needed, places its cursor on the first changed line, and scrolls that line into view.
A burst that names several files shows the file that the watcher named last. The other files enter the change list.

A file that follow opened is a **preview buffer**. The next file that follow opens replaces it.
It becomes a normal buffer when the user edits it or moves the cursor in it.
So a long agent run does not fill the buffer list.

### The View Never Moves While The User Works

No timer decides this. The state of the input decides it.

- A window other than the follow window never moves. An outside change keeps its cursor and its first visible row.
- The follow window moves freely while another window holds the focus.
- While the follow window holds the focus, a move waits for Normal mode without a pending key and without an open question.
- A key of the user that moves the cursor or changes text in the follow window pauses follow.
  The winbar shows `follow paused` and the count. `Space gf` resumes and jumps to the newest change.
- A buffer with unsaved lines can be the target. The merge below applies, and the view still follows.

### Highlight Lifetime

An incoming highlight stays until the user saw the change. The rule needs no timer:

- A change is seen when the user moves the cursor onto one of its lines. A move by follow does not count.
- `]c` and `[c` therefore mark each change that they visit.
- `Space gx` marks every incoming change of the buffer as seen.
- A commit ends nothing by itself. The incoming layer is about the user's attention, not about Git.

A second outside change of the same lines joins the first range. An edit of the user moves
the ranges with the text, as findings move today. A range whose lines the user deletes ends.

### Navigation

| Key | Action |
|---|---|
| `Space gf` | Turn follow on or off for the focused window; resume a paused follow |
| `]c`, `[c` | Next and previous change of the buffer: incoming changes first when one exists, otherwise commit changes |
| `Space gc` | Open the change list: a picker of the files with incoming or commit changes, with a preview |
| `Space gp` | Show the previous text of the change under the cursor in a float, with the name of its source |
| `Space gu` | Bring back the previous text of the change under the cursor, as one undo step |
| `Space gx` | Mark every incoming change of the buffer as seen |

`]c` at the last change of a buffer reports that fact and names the next file of the change list.
A second `]c` opens that file. The change list sorts incoming files first, newest first.
Each key is an action of the registry, so a host and a user configuration can bind it elsewhere.

### The Changes Since The Last Commit

This replaces the diff view (D-030). No separate mode exists, and no key changes its meaning.

- The base is the text of the file at `HEAD`. An untracked file is added as a whole.
- The commit marks show at all times for a file of a repository. A setting turns them off.
- `Space gc` lists every file that the Git status reports as changed, with its mark from the file tree.
- `Space gp` shows the committed lines of one change. `Space gu` brings them back.
- A workspace without a repository has no commit marks. The incoming layer still works.

### A Dirty Buffer And An Outside Change (D-020)

Follow mode needs the merge that D-020 decided. This design covers it, because both read the same difference.

- **Base text.** A buffer keeps the text of its last load or save. The rope shares its storage, so the copy is cheap.
- **Clean buffer.** kvim computes the line difference between the buffer and the file. It applies the difference as one edit transaction.
  The undo history stays, and `u` brings back the text before the outside change. The changed lines become incoming highlights.
- **Dirty buffer.** A three-way merge of the base, the buffer, and the file runs on a worker.
  A change of the file that touches no unsaved line applies as one undo step. The buffer stays modified.
- **Conflict.** Where both changed the same lines, the buffer keeps the user's lines. A conflict color marks them.
  `Space gp` shows the lines of the file, and `Space gu` takes them. kvim writes no conflict markers into the text.
- **Save (D-009).** After a merge without a conflict, `:w` asks nothing, because the buffer holds the outside change.
  With an open conflict, `:w` asks before it overwrites those lines, and `:w!` does not ask.
- **A file written in part.** The worker compares the file identity before and after its read. A difference drops the result.
  The write that changed it sends another burst. A writer that pauses between two writes can still show a short text.
  The next burst repairs the buffer, and each repair is one undo step.
- **A change with equal size and time.** The identity check of slice 19 decides. A write in place that keeps both stays unseen, as today.
- **A deleted or unreadable file.** The buffer keeps its text and its `[!]` mark, as today. It gets no highlight.
- **Recovery.** A merge step is a normal edit, so the recovery record holds it. A restored buffer has no base text.
  The present rule holds for it until its first save or reload: the mark `[!]` and the question at `:w`.

### What A Host Adds

A host such as Maschine names an edit after its agent wrote the file. The call names the
path, a source label, and optionally the changed line ranges. kvim checks that file at
once and attaches the label to the incoming change. `Space gp` and the change list show
the label. Without a host, the label is empty, and nothing else differs.

## Architecture

### Owners

| Part | Owner | Notes |
|---|---|---|
| Changed file paths of a burst | `kvim-runtime`, `watch.rs` | `WatchBatch` gains the set of changed files beside its directories. |
| Line difference and three-way merge | `kvim-core` | Pure functions over ropes. They return hunks and one edit transaction. |
| File check with difference | `kvim-workspace`, `request.rs` and `file.rs` | The present reload check returns hunks and a transaction instead of a whole text. |
| Committed text of one path | `kvim-workspace`, `git.rs` | `git cat-file` under `GitExecutionPolicy`. It runs no filter (D-013). |
| Change marks of a buffer | `kvim-tui`, new unit `changes.rs` | A pure model: ranges, kinds, source labels, and the move with edits. |
| Follow state and the jumps | `kvim-tui`, new session unit `session/follow.rs` | The follow window, the pause rule, and the preview buffer. |
| Change list picker | `kvim-tui`, `session/pickers.rs` | One more source for the present picker. |
| Theme roles | `kvim-ui` | Added, changed, deleted, incoming, and conflict. `SourceChangeEmphasis` becomes the incoming role. |
| Actions and keys | `kvim-input`, `kvim-keymap` | Six actions in the registry and the key table. |
| Settings | `kvim-settings` | One `ChangeSettings` group in `EditorSettings`. |
| Facade | `kvim-embed` | `report_source_change`, the follow state, and the six actions. |
| Binding document | new `docs/changes.md` | `files.md` keeps the reload check and links to it. |

The line difference uses the `imara-diff` crate with the histogram algorithm, as Helix and
gitoxide do. The first slice reviews it under D-011. A refusal there means an own Myers
difference in `kvim-core`.

### The Path Of One Outside Change

1. The watcher publishes a burst. It names the changed files, already without the ignored paths.
2. The event loop reads the burst. For each loaded buffer it queues one check with the buffer identity, generation, and revision.
   For each other file it adds the path to the change list. The loop reads no file.
3. A worker reads the file, compares the identity, and computes the difference or the merge against a snapshot of the rope.
4. The loop accepts the result only while the buffer still holds that generation and revision.
   An obsolete result starts one new check. The loop applies the transaction and adds the hunks to the change marks.
5. The follow unit picks the newest change and queues the jump. A jump to a file without a buffer is a normal open on the file lane (D-017).

The commit marks take a second path. A worker reads the committed text once for each loaded buffer and each `HEAD`.
A second worker job computes the difference for a buffer revision. The Git refresh of the sidebar reports a new `HEAD`.

### Rules From AGENTS.md

- **No file or Git work on the loop.** The loop holds paths, ranges, and identities only. Workers and the process service do the reads.
- **Identity and cancellation.** Each check and each difference job names the buffer, the generation, and the revision.
  A newer revision, a closed buffer, or a setting that turns the marks off ends the job. No job has a deadline (D-023).
- **One runs, one waits.** Each buffer holds one running job and one waiting job of each kind. A newer request replaces the waiting one.
  The Git refresh already works this way.
- **Edits are transactions.** An outside change, a merge, and `Space gu` each apply as one undoable transaction.
- **Staged changes.** The worker computes the whole merge before the loop changes the buffer.
- **Distinct position types.** A hunk holds line ranges. A highlight holds character positions that the buffer validates.
- **Settings.** `ChangeSettings` holds: commit marks on or off, incoming highlights on or off, and whether follow opens files.

### Settings

| Setting | Default | Meaning |
|---|---|---|
| `changes.commit_marks` | on | Color the number column by the difference to `HEAD`. |
| `changes.incoming_highlights` | on | Highlight outside changes until the user saw them. |
| `changes.follow_opens_files` | on | Follow opens a file that no buffer holds. Off: follow moves among loaded buffers only. |

### The Facade And The Hook For A Host

`kvim-embed` exposes four things:

- `WorktreeEditor::report_source_change(SourceChange)`. A `SourceChange` holds a contained path, a `ChangeSource` label, and optional one-based line ranges.
  The label is a bounded string, for example the name of an agent. Construction rejects an empty or oversized label.
- The call queues the check of that path at once, so the host does not wait for the watcher.
  Ranges of the host replace the computed hunks when they fit the text after the check. Otherwise the computed hunks stay.
- `follow_state()` and the six actions as commands, so a host can turn follow on and draw its own indicator.
- A typed outcome and a result to take, as `emphasize_source_change` has today.

`emphasize_source_change` and `clear_source_change_emphasis` end with this plan. The new call covers their use.
It also accepts a dirty buffer, which the present call refuses. The change follows the stability policy of `docs/architecture.md`.

## Limits And Anchors (D-022)

| Value | Bound | Anchor |
|---|---|---|
| Changed files of one burst | none | Structure: each entry names one file of a watched directory. |
| Entries of the change list | none | Structure: one entry for each file of the workspace at most. |
| Ranges of one buffer | none | Structure: one range for each line at most. |
| Jobs for one buffer | one running, one waiting, for each kind | Structure: the newest request replaces the waiting one. |
| Base texts | one for each loaded buffer | Structure. The rope shares its storage with the buffer. |
| Committed text of one file | `files.max_file_bytes` | The limit of a buffer. It is temporary, and the large-file plan removes it. |
| Source label of a host | `NAME_MAX`, 255 bytes | OS: the longest file name. A label is a name of that kind. |
| Window of one burst | 50 ms | The present `WATCH_COALESCE_WINDOW` (D-007). It is a delay, not a limit. |
| Highlight lifetime, pause, and resume | none | No timer exists. A state of the input or of the cursor decides. |
| Run time of one difference | none | D-023: a newer request or a closed buffer ends it. |

No value here needs a decision of the user. The dwell time of open question 12 would be the one exception.

## The Large-File Plan Later

- A large file is not loaded as a whole (D-026), so a line difference of the whole file has no input.
  The change marks model stays, and another producer fills it.
- The natural producer for a large file is growth: the old identity with a larger size marks the new end as incoming.
  This is the `tail -f` case. Any other change marks the buffer as changed without ranges.
- The base text of a large file cannot be a rope. That plan decides whether such a file gets a merge at all.
- Follow mode reads files while other programs shorten them. A memory map then ends kvim with SIGBUS.
  The reads of this plan are plain reads, and the large-file design must keep that property for followed files.
- The bound `files.max_file_bytes` on the committed text ends with that plan.

## Risks

- **Flicker.** A program that writes many files in a short time moves the follow window often. The newest change wins, and no dwell time exists.
- **Half-written files.** The identity comparison catches most cases only. A wrong short text shows until the next burst, and its lines stay highlighted.
- **Mass changes.** A branch switch changes many files in one burst. The change list then holds many paths, and the follow window jumps once.
- **Line endings and filters.** kvim runs no filter (D-013). A file with a clean filter or an end-of-line conversion can differ from `HEAD` in every line.
  The difference compares lines without their line ending. A filtered file shows the mark `?` and no commit marks.
- **Cost of the difference.** A file with many repeated lines is the slow case. The job has no deadline, and a newer revision replaces it.
- **The public interface.** The end of `emphasize_source_change` breaks a host that uses it. Maschine is the known host.
- **A new dependency.** `imara-diff` needs the review of D-011.
- **Seen by the cursor.** A user who reads without moving the cursor keeps the highlights. `Space gx` is the answer.
- **Watch gaps.** A directory without a watch reports no change (Watch Coverage). Follow misses its files, and the present report names the gap.

## Open Questions

Each question has a recommended answer (R) and alternatives (A, B).

1. **Which files does follow mode follow?**
   R: Every file of the workspace that no ignore rule names. The follow window opens a file that no buffer holds.
   A: Loaded buffers only; other files appear in the change list alone.
   B: Every file, also ignored ones such as build output.
2. **Which window follows?**
   R: The window that held the focus when you pressed the key. Other windows never move.
   A: Always the focused window, so the follow moves with your focus.
   B: A new split that kvim opens for the follow and closes with it.
3. **What pauses the follow, and what resumes it?**
   R: `Space gf` toggles it. A cursor move or an edit of yours in the follow window also pauses it, and only `Space gf` resumes.
   A: Only the key pauses; your moves in the follow window are overridden by the next change.
   B: A move of yours pauses, and the follow resumes by itself when the focus leaves that window.
4. **When did you "see" a change, so that its highlight ends?**
   R: When your cursor reached one of its lines (also by `]c`), or by `Space gx` for the whole buffer.
   A: When the lines were visible in the focused window and you pressed any key.
   B: Never by itself; only `Space gx` or a commit ends a highlight.
5. **Do the highlights exist without follow?**
   R: Yes. Outside changes are always highlighted, and follow only adds the moving view. Follow is off at the start.
   A: Highlights exist only while follow is on.
   B: As R, but follow is on at the start.
6. **Which text is the base of "since the last commit"?**
   R: `HEAD`, as your words say. A staged change still shows.
   A: The index, as `gitsigns.nvim` does; a staged change then shows no mark.
   B: A key switches between both.
7. **Are the commit marks always visible?**
   R: Yes, as colors of the line numbers, with a setting to turn them off. No separate view exists.
   A: Off until a key turns them on.
   B: As signs in the sign column, which a diagnostic of the same line then hides.
8. **How does a conflict of the merge show (D-020)?**
   R: The buffer keeps your lines with a conflict color. `Space gp` shows the lines of the file, and `Space gu` takes them.
   A: kvim writes Git conflict markers with both versions into the buffer.
   B: kvim asks at the conflict, as Neovim asks for the whole file.
9. **Does the plan include the key that brings back the previous text of one change (`Space gu`)?**
   R: Yes, as the last slice. It is the "reject" of an agent edit.
   A: No; leave it for the Maschine integration.
10. **What happens to the files that follow opened?**
    R: One preview buffer: the next followed file replaces it, unless you moved or edited in it.
    A: Each stays as a normal buffer.
    B: All of them close when follow turns off.
11. **Are these keys right: `Space gf`, `]c`, `[c`, `Space gc`, `Space gp`, `Space gu`, `Space gx`?**
    R: Yes. Does your Neovim configuration already bind keys for `gitsigns.nvim` that kvim should copy instead?
    A: You name other keys.
12. **Many files change within a second. Does the follow window show each one?**
    R: Yes, the newest change always wins, with no minimum time for one file. This needs no limit.
    A: A minimum time for each file. No anchor exists for that value, so you would name it (D-022).
    B: While changes arrive faster than one burst, the window stays, and it jumps when they stop.
