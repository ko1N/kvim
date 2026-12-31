# Changes And Follow Mode

This document owns the marks for changed lines, the merge of an outside change, and follow
mode. The user approved this design (D-045), and the code follows it.
[`files.md`](files.md#reload) describes the check that applies an outside change.

## Terms

- An **outside change** is a change of a file that a program other than this kvim wrote.
- An **incoming change** is an outside change that the user did not see yet.
- A **commit change** is a difference between a buffer and its committed text.
- The **follow window** is the one window whose view follows incoming changes.
- A **change** in the keys below is one contiguous range of added, changed, or deleted lines.

## Behavior

### Two Layers Of Marks

kvim keeps two kinds of marks for a buffer. Both live in the normal windows.

- **Commit marks.** The number column of a changed line takes a change color: added, changed, or deleted.
  A deletion colors the number of the line after it. The marks compare the buffer with the committed text.
  So they include the user's own edits, as the signs of `gitsigns.nvim` do.
- **Incoming highlights.** The lines of an incoming change take a background color.
  The background keeps the syntax colors and the diagnostic colors.

The sign column stays with the diagnostics, so no mark moves the text sideways.
The marks exist without the follow window. Follow mode only adds the moving view.

### What Is Followed

- **A loaded buffer.** Each outside change applies as one undo step, and its changed lines become incoming highlights.
- **A file of the workspace that no buffer holds.** kvim records the path in the change list and reads nothing.
  The file loads when the follow window or the user visits it.
- **Not followed:** a path that the ignore rules of the watcher or of Git name, and a deleted file.
  A file that is no text and a file above the size limit are not followed either.
  The change list shows a deleted file as deleted.
- **A file outside the workspace.** No watcher observes it (D-027). Its buffer gets highlights at the next check, and no view follows it.

### The Follow Window

`Space gf` turns follow on for the focused window and off again. One window follows at a time.
The winbar of that window shows `follow`, or `follow paused`, and the count of incoming changes.

While follow is on, each burst of the watcher moves the follow window to the newest incoming change.
The window opens the file when needed, places its cursor on the first changed line, and scrolls that line into view.
A burst that names several files shows the file that the watcher named last. The other files enter the change list.
A new file moves the follow window. A temporary file that a later burst shows gone can open for a moment, and the window then gets its previous view back.
A later burst that names it again opens it, and a burst that shows it gone drops it from the change list.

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
- A seen change paints nothing, but it keeps its previous text, so `Space gp` still shows it.
  A new outside change of its lines ends it.

A second outside change of the same lines joins the first range. An edit of the user moves
the ranges with the text, as findings move. A range whose lines the user deletes ends.
The joined range keeps the previous text of each part in line order. A second change that lies wholly inside older ranges adds no previous text,
because the older ranges already hold the text before both changes.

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

Follow mode needs the merge that D-020 decided. Both read the same difference, so this document owns both.

- **Base text.** A buffer keeps the text of its last load or save. The rope shares its storage, so the copy is cheap.
- **Clean buffer.** kvim computes the line difference between the buffer and the file. It applies the difference as one edit transaction.
  The undo history stays, and `u` brings back the text before the outside change. The changed lines become incoming highlights.
- **Dirty buffer.** A three-way merge of the base, the buffer, and the file runs on a worker.
  A change of the file that touches no unsaved line applies as one undo step. The buffer stays modified.
- **Conflict.** Where both changed the same lines, the buffer keeps the user's lines. A conflict color marks them.
  `Space gp` shows the lines of the file, and `Space gu` takes them. The text gets no conflict markers.
- **Save (D-009).** After a merge without a conflict, `:w` asks nothing, because the buffer holds the outside change.
  With an open conflict, `:w` asks before it overwrites those lines, and `:w!` does not ask.
- **A file written in part.** The worker compares the file identity before and after its read. A difference drops the result.
  The write that changed it sends another burst. A writer that pauses between two writes can still show a short text.
  The next burst repairs the buffer, and each repair is one undo step.
- **A change with equal size and time.** The identity check of [`files.md`](files.md#external-change-detection) decides. A write in place that keeps both stays unseen.
- **A deleted or unreadable file.** The buffer keeps its text and its `[!]` mark. It gets no highlight.
- **Recovery.** A merge step is a normal edit, so the recovery record holds it. A restored buffer has no base text.
  The present rule holds for it until its first save or reload: the mark `[!]` and the question at `:w`.

### What A Host Adds

A host such as Maschine names an edit after its agent wrote the file. The call names the
path, a source label, and optionally the changed line ranges. The editor checks that file at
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
| Change marks of a buffer | `kvim-tui`, the unit `changes.rs` | A pure model: ranges, kinds, source labels, and the move with edits. |
| Follow state and the jumps | `kvim-tui`, the session unit `session/follow.rs` | The follow window, the pause rule, and the preview buffer. |
| Change list picker | `kvim-tui`, `session/pickers.rs` | One more source for the present picker. |
| Theme roles | `kvim-tui`, `theme.rs` | Added, changed, deleted, incoming, and conflict. The incoming role took the place of `SourceChangeEmphasis`. |
| Actions and keys | `kvim-input`, `kvim-keymap` | Six actions in the registry and the key table. |
| Settings | `kvim-settings` | One `ChangeSettings` group in `EditorSettings`. |
| Facade | `kvim-embed` | `report_source_change`, the follow state, and the six actions. |

The line difference uses the `similar` crate with the Myers algorithm, which is the default
of Git. [`architecture.md`](architecture.md#dependency-ledger) records the crate (D-011). The
three-way merge is own code over two such differences.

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
- A typed outcome and a result to take: `SourceChangeOutcome` and `take_source_change_result`.

The call took the place of the source-change emphasis of the facade, and it accepts a dirty buffer.
The migration notes of [`architecture.md`](architecture.md#migration-notes) name the removed items.
A report waits for its file, one for each path. The next outside change of the file takes it.
A check that started after the report and found no change ends it.

## Limits And Anchors (D-022)

[`large-files.md`](large-files.md#outside-changes) owns the outside change of a file above the threshold (D-046).

| Value | Bound | Anchor |
|---|---|---|
| Changed files of one burst | none | Structure: each entry names one file of a watched directory. |
| Entries of the change list | none | Structure: one entry for each file of the workspace at most. |
| Ranges of one buffer | none | Structure: one range for each line at most. |
| Jobs for one buffer | one running, one waiting, for each kind | Structure: the newest request replaces the waiting one. |
| Base texts | one for each loaded buffer | Structure. The rope shares its storage with the buffer. |
| Committed text of one file | `files.max_file_bytes` | The limit of a buffer. It is temporary until large files work (D-026). |
| Source label of a host | `NAME_MAX`, 255 bytes | OS: the longest file name. A label is a name of that kind. |
| Window of one burst | 50 ms | The present `WATCH_COALESCE_WINDOW` (D-007). It is a delay, not a limit. |
| Highlight lifetime, pause, and resume | none | No timer exists. A state of the input or of the cursor decides. |
| Run time of one difference | none | D-023: a newer request or a closed buffer ends it. |

No value here needs a decision of the user. The follow window has no minimum time for one file (D-045).

## Known Weak Points

- **Flicker.** A program that writes many files in a short time moves the follow window often. The newest change wins.
- **Half-written files.** The identity comparison catches most cases only. A wrong short text shows until the next burst.
- **Mass changes.** A branch switch changes many files in one burst. The change list then holds many paths, and the follow window jumps once.
- **Line endings and filters.** kvim runs no filter (D-013). The difference compares lines without their line ending.
  A file with a filter shows the mark `?` and no commit marks.
- **Seen by the cursor.** A user who reads without moving the cursor keeps the highlights. `Space gx` ends them.
- **Watch gaps.** A directory without a watch reports no change. Follow misses its files, and the watch report names the gap.
- **Large files.** A file that kvim does not load as a whole gets no line difference (D-026). The design for large files names its producer of marks.
