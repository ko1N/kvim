# Large Files Design

Status: Draft for the user (design round of 2026-12-31). Nothing here is binding yet.
Binding document after the approval: [`docs/text-model.md`](../docs/text-model.md) and [`docs/files.md`](../docs/files.md)
Design lead: Fable (D-031)
Slice plan: [`003-large-files.md`](003-large-files.md)

## Source

The user asked for large files "similar to sublime" (D-026) and said on 2026-12-27:
"for very large files we should not load the complete file but rather stream it (mem
mapped file maybe) like sublime did." On 2026-12-31 the user added three rulings:

- One threshold separates two paths. Below it a file loads completely and Tree-sitter colors it.
  Above it the file streams and `syntect` colors it. The user named "128 megs or something".
- The streaming path has no cap. "We should handle much bigger datasets with sublimes streaming approach."
- The threshold needs an anchor in the real world. "if you find a better value than 128mb let me know".

This plan is also the plan "Remove the remaining limits" (D-022). It ends each value that
`001-limit-decisions.md` marks as temporary. That file holds no labels DC-3 to DC-13.
This design reads its section "Temporary values" as their content.

## Terms

- A **whole file** is a file at or below the threshold. kvim loads it completely into a rope, as today.
- A **large file** is a file above the threshold. kvim reads only the parts that it shows, searches, or saves.
- A **page** is 64 KiB of a large file at a fixed offset. It is the unit of a read and of the cache.
- The **page index** holds, for each page, its line count, its character count, and a checksum.
- A **piece** names a run of text: a byte range of the file, or a range of the change store.
- The **change store** holds each text that the user added to a large file. It only grows.
- **Resident** text is text that the event loop holds in memory at this moment.

## User Stories

1. I open a 40 GiB log. Its first lines show at once, and a bar shows how far kvim has read.
2. I scroll, search, and jump to a line in that file, and the editor never stops reacting to keys.
3. I change one line of a 40 GiB file and save it. `u` works before and after the save.
4. kvim uses a small and fixed amount of memory for the file, however large the file is.
5. The file has colors while it is large, and it has colors while a slow parse still runs.
6. The log grows while I read it. The new lines arrive, and follow mode shows them.
7. Another program shortens or replaces the file. kvim does not crash and shows no wrong text.
8. kvim or the machine stops. My unsaved changes of the large file come back.
9. A slow command on a large file tells me what it waits for, and `Ctrl-C` stops it.
10. A picker shows more rows while I scroll, and no list ends at an arbitrary count.
11. As a host, I learn that a buffer is large and how far its load is, and I can read a range of it.

## What Other Editors Do

| Topic | Sublime Text | Neovim | VS Code | Zed, Helix, `less` | What kvim takes |
|---|---|---|---|---|---|
| Load | Reads the complete file into memory on a background thread. Shows the read part at once, with a progress bar. | Reads the complete file into its block store before the first frame. `Ctrl-C` stops the read. | Loads completely. Asks above 1 GiB. | Zed and Helix load completely into a rope. `less` reads only what it shows. | The view at once and the progress of Sublime Text. The partial read of `less`. |
| Colors | Regex syntax, line by line, with a saved state for each line. Colors follow the load. | Tree-sitter or regex syntax. Both slow down on a large file; plugins turn them off at 1.5 or 2 MiB. | No colors above 20 MiB or 300,000 lines. No colors behind 20,000 characters of a line. | Zed and Helix parse the whole file with Tree-sitter. `less` has none. | A line-based regex engine above the threshold (`syntect`). |
| Search | Runs in the background over the loaded text. | Runs on the main loop. `Ctrl-C` stops it. | Works, with limits on some operations above 256 MiB. | `less` scans forward from the view and can be stopped. | A worker scans, and `Ctrl-C` stops it. |
| Undo | In memory. | In memory, with an undo file that stores changes. | In memory. | In memory. | Changes only, in memory and in the state files. |
| Save | Writes the complete text. | Writes the complete text, with a backup option. | Writes the complete text. | Zed and Helix write the complete text. | A staged write and a rename, streamed from the pieces. |
| Outside change | Reloads a clean file. Asks for a dirty one. | Checks at a focus event. Asks for a dirty one. | Reloads a clean file. | `less +F` follows growth. | Growth becomes incoming lines. Each other change reloads or asks. |
| Line wrap | Wraps in the background. | Wraps the visible lines only. | Turns wrap off for a large file. | `less` wraps the visible lines. | Wrap and width only for visible lines. |
| Memory | About the file size, plus the syntax states. | About the file size; the block store can spill into its swap file. | Several times the file size. | Zed and Helix: file size plus the syntax tree. `less`: small. | Bounded for a large file: the cache, the index, and the changes. |

Sublime Text does not stream. It reads the whole file into memory, and it stays usable during that read.
So kvim takes its behavior during the load and its color engine. The storage follows `less` and the
piece table of classic editors, because the user wants sizes that no memory holds.
I read the VS Code values in its source on 2026-12-31. The Sublime Text and Neovim rows rest on my knowledge of them; I ran neither for this round.

## The Threshold

The threshold decides three things at once: the storage, the color engine, and the language servers.
The rope is not the bound. Tree-sitter is. A throwaway benchmark measured both on one machine.

| File | Read and build the rope | Rope memory | Tree-sitter parse | Syntax tree memory | Parse after one typed character |
|---|---|---|---|---|---|
| 7 MiB Rust | 24 ms | 8 MiB | 1.4 s | 215 MiB | 69 ms |
| 22 MiB Rust | 69 ms | 26 MiB | 4.2 s | 642 MiB | 174 ms |
| 36 MiB Rust | 110 ms | 42 MiB | 4.8 s | 1,069 MiB | 679 ms |
| 65 MiB Rust | 206 ms | 75 MiB | 11.4 s | 1,923 MiB | 688 ms |
| 130 MiB Rust | 356 ms | 150 MiB | 24.9 s | 3,847 MiB | 1,614 ms |
| 128 MiB JSON | not measured | not measured | 21.2 s | 4,640 MiB | 596 ms |

Machine: AMD Ryzen 9 5950X, 125 GiB memory, NVMe disk, Linux 6.14, Rust 1.97.1, release build.
Input: the Rust sources of this repository, repeated. Crates: `ropey` 1.6.1, `tree-sitter` 0.27.2, `tree-sitter-rust` 0.24.2.
The benchmark lived in `/tmp` and is not committed. The parse speed was 5 to 7 MiB each second at every size.
The syntax tree took about 30 times the size of the text. I did not measure macOS.

Published values of other tools:

| Source | Value | Meaning |
|---|---|---|
| VS Code, `LARGE_FILE_SIZE_THRESHOLD` in `textModel.ts` | 20 MiB | Above it: no tokens, no wrap, no folding. A second rule is 300,000 lines. |
| VS Code, `_MODEL_SYNC_LIMIT` in `textModel.ts` | 50 MiB | Above it no extension sees the text, so no language server works. |
| VS Code, `LARGE_FILE_HEAP_OPERATION_THRESHOLD` | 256 MiB | Above it some whole-text operations are refused. |
| `bigfile.nvim`, `snacks.nvim` bigfile | 2 MiB, 1.5 MiB | Above it Tree-sitter, language servers, and more turn off. I found neither in `~/.config/nvim`. |
| Tree-sitter, `api.h` | 4 GiB | Byte offsets are `uint32_t`. No larger text can be parsed at all. |
| Language server protocol | none | It defines no document size. A position is an integer below 2^31. |

My recommendation is **20 MiB**. The anchor is the published threshold of VS Code for the same event:
the point where the editor stops its normal tokens. It does not depend on one machine (D-022).
The measurement agrees with it: at 22 MiB the tree costs 642 MiB and a keystroke 174 ms of parse.
At 128 MiB the tree costs about 4 GiB, the first colors need 25 seconds, and a keystroke needs up to 1.6 seconds.
Question 1 asks the user. The design below writes `T` for the chosen value.

## Behavior

### Opening A Large File

- kvim decides by the file size at the open. A file above `T` opens as a large file.
- The first page shows as soon as it is read. The winbar shows `loading 37 %` until the index is complete.
- The buffer holds the lines that the index has reached. It grows at its end while the load runs.
- The user can move, search, and edit in the loaded part at once. An edit does not stop the load.
- `G`, `:N`, and a search that pass the loaded part wait. The wait notice names the load, and `Ctrl-C` stops the command (D-023).
- `Ctrl-C` without a waiting command, or a close of the buffer, stops the load. The loaded part stays as a read-only buffer.
- The load reads the file one time from start to end. It validates UTF-8 and builds the page index.
- A file that is not UTF-8 ends its load at that byte. The valid part stays read-only, and a message names the offset.

A whole file loads as today, on the file lane. Above the wait notice delay it shows the same progress.

### What Works In A Large File

| Feature | Large file | Reason |
|---|---|---|
| Motions, operators, Insert mode, registers, counts, dot-repeat | yes | They read text through the same buffer interface. |
| Undo and redo, 1,000 steps | yes | A step holds pieces, not copies of the text. |
| `/`, `?`, `n`, `N`, `*` | yes, on a worker when the match is far | See Search. |
| Line numbers, `:N`, `G`, `gg`, marks, the jump list | yes | The page index gives each line. |
| Syntax colors | `syntect`, for the visible lines | See The Color Engine. |
| Save, `:w path` | yes, streamed | See Saving. |
| Crash recovery, the undo file | yes, changes only | See State Files. |
| Follow of growth, incoming highlights | yes | See Outside Changes. |
| Language servers, formatter, format on save | no | Each needs the complete text in one message or one pipe. |
| Commit marks, `Space gp` and `Space gu` on a commit change | no | No line difference of the whole file exists. |
| Merge of an outside change with unsaved lines | no | Same reason. kvim asks at `:w` (D-009). |
| Tree-sitter indent and syntax text objects | no | No syntax tree exists. The indent copies the line above. |
| A yank or a delete into a register above `T` bytes | the text change works; the register stays empty | A register lives in memory. A message says so. |
| Workspace search with `rg` | yes | `rg` reads the file itself. |

kvim shows one notice when a large file opens. It names the features that are off.

### Long Lines

A file can hold one line of many GiB. No part of kvim reads a complete line for a frame.

- A window keeps its horizontal place as a character of the line, not as a cell count from the line start.
  The frame measures cells from that character to the right edge only.
- A tab in a line of more than 65,535 characters aligns from that character. Shorter lines align as today.
- `$`, `0`, `f`, and `w` on such a line read pages as every other command does. A far target runs on a worker.
- The line input measures only the part that it draws. This ends the linear cost that plan 001 recorded.

### Search

- A frame colors the matches of the visible lines, as today.
- `n` first reads the resident text. When the next match is not there, the same search runs on a worker.
- The worker reads pages in order from the cursor. The wait notice shows the percent, and `Ctrl-C` stops it.
- The search matches inside one line, as today. A line above `T` bytes is read in windows of `T` bytes that overlap by one page.
  A match longer than one page that crosses such a window edge can be missed. A message names this for such a line.
- The same rule moves the whole-text pass of a whole file off the event loop (see Residency).

### Saving

1. The loop sends the piece list, the change store handle, and the revision to the file lane.
2. The worker checks the kind, the permission, and the file identity, as today.
3. It writes each piece in order to a private temporary file in the target directory.
4. It flushes the file, renames it over the target, and synchronizes the directory.
5. The buffer then holds one piece over the new file, and the page index of the new file.
   The worker builds that index during the write, so no second read is needed.

- The save needs free space of the new file size. The old file stays complete until the rename.
- A full disk ends the save with the system's message, and the worker removes the temporary file.
- The notice shows the percent. `Ctrl-C` stops the save before the rename (D-024).
- On Linux the worker copies an unchanged piece with `copy_file_range`. A file system with shared extents then copies no data.
  macOS has no such call for a part of a file, so it copies the bytes.
- Undo after the save: an older step can name bytes of the old file. kvim keeps that file open while such a step exists.
  The system frees its space when the last such step leaves the history or the buffer closes.
- A write in place (hard link, foreign owner) first writes the complete staged copy, then copies it over the target.
  This is the backup copy of [`files.md`](../docs/files.md#write-in-place). It needs the same free space.

### Outside Changes

kvim keeps the file open and reads with plain positioned reads. It never maps the file into memory.
A shortened file therefore gives a short read and a typed result, never a signal (D-026).

| Event | How kvim sees it | Clean buffer | Buffer with changes |
|---|---|---|---|
| The file grows | Same file number, larger size, the checksum of the old last page still fits | The index continues. The new lines are an incoming change. Follow jumps to them. | The same. The user's changes stay, because growth touches no existing piece. |
| Another file takes the path (a save by rename) | Another file number | kvim loads the new file and keeps the line of each view. The buffer is marked changed without ranges. | The mark `[!]`. The open descriptor still reads the old bytes, so the text stays correct. `:w` asks (D-009). |
| The file changes in place | A page fails its checksum, or the size or the time differ without growth | As the row above. | The mark `[!]` and a read-only buffer. Pieces of changed pages cannot be trusted. The recovery record keeps the user's text. |
| The file shrinks or disappears | A short read, or no file | The buffer keeps its resident text and the mark `[!]`. | As the row above. |

Each page read compares the page with the checksum of the index. So kvim never mixes old and new bytes silently.
The change list shows a large file without ranges. `]c` and `[c` work for the incoming lines of a growth.

### The Color Engine

| Buffer | Engine |
|---|---|
| Whole file, Tree-sitter analysis present | Tree-sitter, as today |
| Whole file, first analysis not there after the wait notice delay of 1 second | `syntect` for the visible lines, until the analysis arrives |
| Whole file whose language has no grammar but a `syntect` syntax | `syntect` |
| Large file | `syntect` for the visible lines |

- `syntect` parses line by line, and the state after a line is a small value that kvim can keep.
- A worker parses the lines from the nearest kept state to the end of the view. It keeps a state at each page start that it passes.
- A jump into the middle has no state above it. The worker then starts one screen above the view with a fresh state.
  Colors can be wrong there until a construct ends, for example inside a long comment. Sublime Text avoids this, because it parses from the start.
- A line of more than 65,535 characters gets no colors, and the state after it starts fresh.
  The anchor is the widest row that a terminal reports, as for a matched line of a picker.
- A newer view or a newer revision replaces the waiting job. Nothing parses on the event loop.

### Language Servers And The Formatter

A language server needs the complete text in one `didOpen` message. So a large file gets no server.
A whole file keeps its servers, also when it is far larger than 4 MiB today.
`LSP_DOCUMENT_BYTES_MAX` becomes `T`. The formatter follows the same rule.

## Architecture

### The Text Model

`TextBuffer` of `kvim-core` stays the one text type. It gets two storages:

- **Rope**, as today, for a whole file.
- **Paged**, for a large file: a balanced tree of pieces. Each node sums the bytes, characters, and line breaks below it.
  So a position converts between a byte offset, a character position, and a line in logarithmic time.

A piece of the file takes its sums from the page index. The tree is persistent: an edit shares each unchanged node.
A snapshot and an undo step are therefore one pointer. `kvim-core` still does no input and no output.
It reads page text through a `PageSource` that its owner supplies.

The page index holds three values for each page: the line breaks, the characters, and a 64-bit checksum.
It stores the first two as running totals. It needs about 24 bytes for 64 KiB, which is 1/2,700 of the file size.
A 100 GiB file needs 38 MiB. This is the only part that grows with the file.

The loaded text of a large file keeps its bytes exactly. A page decodes to the logical text: `\r\n` reads as one line break.
A save writes an unchanged piece byte for byte, so a file with mixed line endings keeps them.
A file without a final line ending gets one as a piece of the change store, as the rope load adds one today.

### Residency

The event loop must not read a file, and it must not scan a long text. One rule covers both storages.

- Each window pins the pages of its visible lines and one page on each side. This text is resident.
- A read on the event loop succeeds for resident text. Any other read returns the typed result `NotResident`.
- The session runs each command on a copy of the editor state and a snapshot of the buffer. Both copies are cheap.
- With `NotResident`, the session drops the copy and holds the input, as it does for a paste (D-017).
  The same pure command then runs on a worker. There the `PageSource` reads pages and checks the cancel signal at each page.
- The loop applies the result while the buffer still has the revision of the request. Then the held input runs.
- After 1 second the wait notice names the command. `Ctrl-C` stops it and drops the held input.
- A rope has the same rule: text outside the pinned ranges is not resident for the loop. The worker reads the rope snapshot.

This closes gate G-1: the pair scan, the text object scan, the whole-text search pass, and each counted motion leave the loop.
It needs no classification of commands and no new number. A page is a buffer size, not a limit: no text becomes unreachable.
The cost is the read interface. Each text read of `kvim-core` returns a result, and `kvim-editor` passes it on.

### Owners

| Part | Owner | Notes |
|---|---|---|
| Piece tree, page index type, `PageSource`, `NotResident` | `kvim-core` | Pure. A seeded random test compares the paged storage with the rope. |
| Fallible reads in motions, operators, text objects, search | `kvim-editor` | A mechanical change. The functions stay pure. |
| Index pass, page reads, page cache, change store, streamed save | `kvim-workspace`, new units `paged/` | Positioned reads through the open rule of `open.rs`. |
| Recovery record and undo file that store changes | `kvim-workspace`, `recovery.rs` and `undo_file.rs` | New format versions. Old files are ignored, as the invalidation rule says. |
| Command copies, the hold, the worker run, load state, growth | `kvim-tui`, new session units | `session/residency.rs` and `session/large_file.rs`, so no session file grows (D-044). |
| `syntect` engine and the scope-to-role table | `kvim-syntax`, feature `engine-syntect`, off by default | It returns the same `SyntaxRole` spans as the Tree-sitter path. |
| The engine rule and the visible-range jobs | `kvim-language` | The language adapter names the `syntect` syntax of a language. |
| No server above `T` | `kvim-language`, `kvim-lsp` | One typed refusal, shown once. |
| Streamed process output, lists that load rows | `kvim-runtime`, `kvim-workspace`, `kvim-ui` | See Lists And Floats. |
| Settings | `kvim-settings` | See Settings. |
| Facade | `kvim-embed` | See The Facade. |

### The Path Of One Large Open

1. The file lane opens the file, reads its identity and its first page, and returns both.
2. The loop publishes the buffer with the paged storage and an index of one page.
3. An index job reads the file in order. It reports each batch of pages with the buffer identity and generation.
4. The loop appends each batch to the index. The buffer grows at its end, and no existing position moves.
5. A window that moves asks the page service for its pages. The loop pins them when they arrive.
6. The end of the file ends the job. A growth of the file later starts it again at the old end.

### Rules From AGENTS.md

- **No file work on the loop.** The loop holds pieces, index totals, and pinned pages. Workers do each read and each write.
- **Identity and cancellation.** Each index batch, page read, command run, save, and color job names the buffer, the generation, and the revision.
  A newer request, a closed buffer, or `Ctrl-C` ends it. No job has a deadline (D-023).
- **One runs, one waits.** A buffer has one index job, one command run, one save, and one color job. A window has one waiting page request.
- **Edits are transactions.** An edit of a large file is one transaction on the piece tree, and one undo step.
- **Staged changes.** A save writes the complete temporary file before the rename. The buffer changes only after it.
- **Distinct position types.** A file offset of a page is a new type. It is never a `ByteOffset` of the buffer text.
- **Portable boundaries.** Positioned reads, `copy_file_range`, and the free-space check sit behind the file boundary of `kvim-workspace`.

### State Files

Both state files store changes only, for both storages. This ends the three `UNDO_FILE_*` values.

- **Recovery record.** It holds the baseline, the path, and an appended log of transactions.
  The baseline of a whole file is its length and hash, as today. The baseline of a large file is its identity and the checksum of the index.
  Each checkpoint appends the new transactions and synchronizes. A save or a clean buffer removes the record.
  A restart replays the log over the file. A file whose baseline differs gets the present recovery question.
- **The change store of a large file is that log.** The added text exists once: in the record and in its cache in memory.
- **Undo file.** It holds the hash of the saved text and a chain of changes, each with its removed and its inserted text.
  It holds no base text. Undo walks the chain backward from the saved text. Each change carries a checksum.
- The undo file keeps the newest steps whose texts sum to `T` bytes at most. The step count follows `UNDO_HISTORY_ENTRIES_MAX`.
- A step of a large file that removed more than that stays in memory for the session only.

### Lists And Floats

These are the other temporary values of `001-limit-decisions.md`. They are no large-file work, but this plan owns them.

- **Streamed process output.** A process request can return its output in parts. The reader stops reading while the consumer holds enough.
  The pipe then stops the process. This ends `RIPGREP_OUTPUT_BYTES_MAX` and the bounds of the Git status read.
- **Lists that load rows.** A picker keeps the rows that the user reached and one screen more. A scroll to the end asks for the next part.
  A file walk sends every path to the matcher on its worker, and the list shows the best rows.
  This ends `RIPGREP_MATCHES_MAX`, `PICKER_CANDIDATES_MAX`, `SELECTOR_CANDIDATES_MAX`, and `WALK_FILES_MAX`.
- **A float that scrolls.** The language float keeps the complete answer and scrolls. This ends the `FLOAT_*` values and the `MARKUP_*` values except the nesting depth.

### Settings

| Setting | Default | Meaning |
|---|---|---|
| `files.large_file_bytes` | `T` | A file above it opens as a large file. It replaces `files.max_file_bytes`. |
| `files.large_file_colors` | on | Color a large file with `syntect`. |
| `files.recovery_enabled`, `files.undo_file` | as today | They also cover large files. `files.recovery_max_bytes` ends. |

Every setting lives in `EditorSettings`. The page size and the cache size are constants with anchors, not settings.

### The Facade

- `settings.files.max_file_bytes` and the error `TooLarge` end. A host that set the value sets `large_file_bytes` instead.
- `WorktreeEditor` reports for each buffer whether it is large, and its load state: the read bytes and the total.
- A host reads a range of a buffer through a new call that returns a typed outcome to take, as other requests do.
  `MemoryEditor::text` stays, because a memory editor is always a rope.
- A call that needs the complete text of a large file returns a typed refusal.
- `report_source_change` works for a large file. Line ranges of the host are ignored there, and the growth rule decides.
- The change follows the stability policy of `docs/architecture.md`, with a migration note.

## Limits And Anchors (D-022)

| Value | Bound | Anchor |
|---|---|---|
| Threshold `T` | question 1; 20 MiB recommended | The user's choice. Recommended source: the large-file threshold of VS Code. |
| Size of a large file | none | The disk. Hard limit: a file offset is a signed 64-bit value of the system (2^63 - 1). |
| Lines and characters of a buffer | none | 64-bit counts. |
| Page | 64 KiB | A buffer size, not a limit. It is a multiple of the 4 KiB and 16 KiB pages of both systems. |
| Page cache of one buffer | `T` bytes | kvim holds no more of a large file in memory than of the largest whole file. |
| Pinned pages | none | Structure: the rows of each window and one page on each side. |
| Page index | 1/2,700 of the file size | Structure: three values for each page. |
| One text in memory: register, clipboard text, held paste, formatter output, ignore file, server document | `T` | The same rule. These replace each value that follows `FILE_BYTES_MAX` today. |
| Size of a rope buffer after edits | none | Neovim: memory only. The load decides the storage. |
| Undo steps | 1,000 | Neovim `undolevels`, as today. |
| Undo file texts | `T` | The same rule as one text in memory. |
| Recovery log | none | Structure: the changes since the last save. A save removes it. |
| Line with colors | 65,535 characters | The widest row that a terminal reports. |
| Jobs of one buffer | one running and one waiting of each kind | Structure. |
| Open descriptors | none | The system refuses, and kvim shows the cause. |
| Rows of a list, bytes of a float, output of a process | none | Structure: what the user reached; the pipe stops the process. |

## Interaction With Earlier Items

| Item | Result |
|---|---|
| `BUFFER_BYTES_MAX`, `FILE_BYTES_MAX`, `BufferBytesMax` | End. `T` replaces them where one text must fit in memory. |
| `RECOVERY_BYTES_MAX`, `RECOVERY_RECORD_BYTES_MAX` | End with the record that stores changes. |
| `UNDO_FILE_STEPS_MAX`, `UNDO_FILE_CHANGE_BYTES_MAX`, `UNDO_FILE_BYTES_MAX` | End. The steps follow the history, and the texts follow `T`. |
| `COPIED_TEXT_BYTES_MAX`, `REGISTER_BYTES_MAX`, held paste sum, `IGNORE_FILE_BYTES_MAX`, `FORMATTER_OUTPUT_BYTES_MAX`, `LSP_DOCUMENT_BYTES_MAX` | Follow `T`. |
| Gate G-1: text object scan, pair scan, row scan | Closed by Residency and Long Lines. |
| `n` reads the complete text on the loop | Closed by Residency. |
| The query walk of an analysis visits the whole tree after each edit | The walk covers the visible lines. One slice owns it. |
| A formatter run and a server open copy the text on the loop | The copy is a rope snapshot. The worker builds the string. |
| `COUNT_MAX` 999,999,999 | Already in the code. A counted motion over far text now runs on a worker. |
| `tab_width` 1 to 255 | Stays. The Long Lines rule needs no wider range. |
| The line input linear cost | Closed by Long Lines. |
| Lists, streamed output, floats | See Lists And Floats. |
| Follow mode, "The Large-File Plan Later" in the follow design | Growth is the producer of incoming lines. No merge and no commit marks for a large file. |
| The bound of the committed text (`files.max_file_bytes`) | `T`: a file above it has no commit marks. |
| The first-release gate of the Git status read | Closed by the streamed output. |

## The `syntect` Evaluation (D-011)

I resolved and ran `syntect` 5.3.0 in a throwaway package outside the workspace. `Cargo.toml` is unchanged.

| Point | Finding |
|---|---|
| Version and age | 5.3.0, released 2025-09-27. Older than the 14 days of D-011. |
| License | MIT. |
| MSRV | The crate declares none. `fancy-regex` 0.16.2 declares 1.66. It built with Rust 1.97.1. I did not build with 1.94.1. |
| Features | `parsing`, `default-syntaxes`, `regex-fancy`. No C code: the `onig` engine stays off. No themes, no HTML, no property-list or YAML loader. |
| New crates | `syntect`, `fancy-regex` 0.16.2, `bit-set` 0.8, `bit-vec` 0.8, `bincode` 1.3.3, `flate2`, `miniz_oxide`, `adler2`, `simd-adler32`, `crc32fast`, `fnv`. |
| Duplicates | None found. `regex-automata` 0.4.19, `regex-syntax` 0.8.12, `memchr`, `thiserror` 2, and `serde` are the versions of `Cargo.lock`. The adoption slice runs the ban check. |
| **Advisory** | **`cargo deny` fails: `bincode` 1.3.3 is unmaintained (RUSTSEC-2025-0141).** `parsing` always pulls it in. The main branch of `syntect` no longer names `bincode`, but no release holds that yet. |
| Regex engine | `fancy-regex` is pure Rust. It hands a pattern without look-around to the `regex` crate and runs the rest with backtracking. |
| Speed, many short lines | Plain text 135 MiB/s, JSON 2.6 MiB/s, Rust 0.2 MiB/s, JavaScript 0.2 MiB/s. Rust is about 4,000 lines each second. |
| Speed, one long line | 64 KiB: JSON 25 ms, Rust 425 ms. 8 MiB: JSON 2.5 s, Rust 12.7 s. One line cannot be stopped in the middle. |
| Start in the middle | A fresh state agreed with the true state after 1 to 9 lines in 8 of 10 starts. A start inside a raw string never agreed again. |
| Saved states | `ParseState` is 56 bytes plus its stack. A copy and a comparison took under 1 microsecond. It can be kept for each page. |
| Syntax data | 75 syntaxes of Sublime Text in one packed file inside the crate. The test program was 3.9 MB with them. |
| Syntax licenses | The crate is MIT. The syntax files come from the Sublime Text packages, whose own permissive text is no SPDX license. `cargo deny` does not see it. |
| Coverage | Present: Bash, C, C++, CSS, Go, HTML, JavaScript, JSON, Lua, Markdown, Python, Rust, SQL, XML, YAML. Missing of our grammars: assembly, fish, GLSL, Nix, SCSS, Terraform, TOML, TSX, TypeScript, Zig. |
| More syntaxes | A missing syntax needs the YAML loader, which pulls in `yaml-rust` 0.4.5. That crate has an unmaintained advisory too; I did not run the check for it. |

Conclusions:

- The engine fits the task: line states, a pure Rust path, and no new duplicate.
- It is slow. kvim can color the visible lines and never a whole large file. The design does exactly that.
- It fails the supply-chain policy today through `bincode`. Question 6 asks the user.
- Ten of our languages have no syntax in the default set. Question 7 asks the user.

## What Stays Limited

- A large file has no language server, no formatter, no commit marks, no merge, and no Tree-sitter features. Each needs the whole text.
- Colors after a jump into the middle of a large file can be wrong until a construct ends.
- A regex match longer than one page inside a line above `T` bytes can be missed.
- A register takes at most `T` bytes. A larger delete works and fills no register.
- A save of a large file needs free space of the file size, also for one changed byte.
- Before the index reaches a line, a jump to it waits. A slow disk makes this wait long for a file of hundreds of GiB.
- A file that is not UTF-8 opens only up to its first invalid byte, and read-only.
- A file that another program rewrites in place under unsaved changes becomes read-only. kvim cannot rebuild its old bytes.

## Risks

- **The read interface.** Each text read becomes fallible. This touches most of `kvim-editor` and parts of `kvim-tui`. It is mechanical but wide.
- **Running a command twice.** A command runs on the loop and then again on a worker. Both runs must be pure. A hidden side effect would apply twice.
- **Two storages.** Each buffer feature needs a test for both. The seeded random test of the storages is the main guard.
- **The index pass on a slow disk.** A network drive can need hours for 100 GiB. The file stays usable from its start, and `Ctrl-C` stops the load.
- **Checksums cost time.** The pass hashes each byte. `xxhash-rust` is in the lock file through `notify`; a direct use needs the D-011 review.
- **Disk space after a save.** The old file stays open for undo and holds its space. A user sees less free space than expected.
- **Growth detection.** A program that rewrites the tail and then appends looks like growth until a page fails its checksum.
- **`syntect`.** The advisory, the speed, the missing syntaxes, and the wrong colors after a jump.
- **The public interface.** `max_file_bytes` and `TooLarge` end. Maschine is the known host.
- **Size of the work.** This is the largest plan so far. The slice plan orders it so that each part is usable alone.

## Platform Notes

- **Linux.** `pread`, `copy_file_range`, and `statvfs` exist. An unlinked open file keeps its data. inotify reports each append of a log.
- **macOS.** `pread` and `statvfs` exist. No call copies a part of a file without the data, so a save copies bytes.
  FSEvents reports a growing file late and in groups; the incoming lines then arrive in larger steps.
  The memory page is 16 KiB on Apple silicon. The 64 KiB page of kvim is a multiple of it.
- **Both.** No memory map is used. A positioned read needs no shared file position, so workers read one descriptor in parallel.
  The user runs the macOS chain at the closeout, as for plan 002.

## Open Questions

1. **The threshold.** Which size separates a whole file from a large file?
   - Recommended: 20 MiB. Anchor: VS Code stops its normal tokens there. Measured: the syntax tree of 22 MiB needs 642 MiB and 4 seconds.
   - Alternative: 50 MiB. Anchor: VS Code gives no text to a language server above it. The tree needs about 1.5 GiB.
   - Alternative: 128 MiB, your first value. The tree needs about 4 GiB, the first colors 25 seconds, and one keystroke up to 1.6 seconds of parse.
2. **A file that crosses the threshold by editing.** A 19 MiB file grows to 21 MiB, or a large file shrinks.
   - Recommended: the storage is fixed at the open. The colors and the language servers follow the present size, in both directions.
   - Alternative: everything is fixed at the open, until the next open of the file.
   - Alternative: the storage also changes, at the next save.
3. **Language servers above the threshold.**
   - Recommended: none. The notice at the open says so.
   - Alternative: none, plus a command that starts the servers for this buffer when the text fits in memory.
4. **A jump behind the loaded part while the load runs** (`G`, `:5000000`).
   - Recommended: the command waits with the progress notice, and `Ctrl-C` stops it. Line numbers are always exact.
   - Alternative: `G` shows the end at once, without line numbers until the load reaches it, as `less` does. This costs a second position model.
5. **Keep the page index for the next open.** A 100 GiB file needs one full read before `G` works.
   - Recommended: yes. kvim stores the index in the state directory, as it stores undo files. The file identity and one checksum validate it.
   - Alternative: no. Each open reads the file again; nothing about the file stays on disk.
6. **`syntect` and the `bincode` advisory.** The supply-chain check of D-011 fails today.
   - Recommended: one named exception in `deny.toml` for `bincode` 1.3.3, removed with the next `syntect` release. The crate only decodes data that kvim ships.
   - Alternative: wait for that release. Large files then start with plain text.
   - Alternative: write the line engine in kvim. This is months of work, and I do not recommend it.
7. **Languages without a `syntect` syntax** (assembly, fish, GLSL, Nix, SCSS, Terraform, TOML, TSX, TypeScript, Zig).
   - Recommended: plain text for them in this plan. A later slice adds syntax files, each with a license check.
   - Alternative: add them in this plan. It needs a second exception (`yaml-rust`) or a packed file that a tool builds.
8. **The syntax files of Sublime Text.** Their license text is permissive, but it is no license of the D-011 list.
   - Recommended: accept them, and record the text in the dependency ledger.
   - Alternative: ship only syntaxes with a listed license. I have not counted how many remain.
9. **A file that is not UTF-8** above the threshold. Logs often hold a few invalid bytes.
   - Recommended: the valid part opens read-only, and a message names the offset. The text model stays strict.
   - Alternative: show each invalid byte as a replacement character and keep the buffer read-only as a whole.
10. **A save needs free space of the file size.**
    - Recommended: accept it. The save is atomic, and Linux file systems with shared extents copy nothing.
    - Alternative: add a save in place that writes only the changed pages when the size is equal. A crash during it can damage the file.
11. **Colors while a slow Tree-sitter parse runs** in a whole file.
    - Recommended: `syntect` steps in after 1 second without colors. The colors can shift a little when Tree-sitter takes over.
    - Alternative: plain text until Tree-sitter is ready, as today.
12. **The order of the work.** The plan holds large files, the lists, and the scrolling float.
    - Recommended: large files first, then lists and floats, in one plan with one closeout.
    - Alternative: split lists and floats into their own plan, so large files close earlier.
