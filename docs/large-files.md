# Large Files

This document owns the two storages of a buffer, the threshold between them, and the
behavior of a file above the threshold. The user approved this design (D-046).
The code reaches it in steps. Until then the bounds of [`text-model.md`](text-model.md#size-limits) hold.
The coordinates and the transactions belong to [`text-model.md`](text-model.md).
The save, the recovery, and the check of a whole file belong to [`files.md`](files.md).

## Terms

- A **whole file** is a file at or below the threshold. kvim loads it completely into a rope, as today.
- A **large file** is a file above the threshold. kvim reads only the parts that it shows, searches, or saves.
- A **page** is 64 KiB of a large file at a fixed offset. It is the unit of a read and of the cache.
- The **page index** holds, for each page, its line count, its character count, and a checksum.
- A **piece** names a run of text: a byte range of the file, or a range of the change store.
- The **change store** holds each text that the user added to a large file. It only grows.
- **Resident** text is text that the event loop holds in memory at this moment.
- `T` is the threshold, 20 MiB. The constant `LARGE_FILE_BYTES` holds it.

## The Threshold

The threshold is 20 MiB (D-046). It decides three things at once: the storage, the color engine, and the language servers.
The anchor is the published threshold of VS Code for the same event (D-022).
Above `LARGE_FILE_SIZE_THRESHOLD` in its `textModel.ts`, VS Code stops its normal tokens.
The rope is not the bound, because it loads 130 MiB in under half a second. Tree-sitter is the bound.
Its syntax tree takes about 30 times the size of the text, and it parses 5 to 7 MiB each second.
These two numbers are a measurement on one machine. They confirm the value, and they are not its anchor.

The storage is fixed at the open of a file. The colors and the language servers follow the present size of the buffer.
A whole file that grows above the threshold keeps its rope and changes its color engine.
A large file that shrinks below it keeps its paged storage, and Tree-sitter and the servers start.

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
- The line input measures only the part that it draws. Its cost does not depend on the length of the line.

A long line holds more than 65,535 characters. A short line reads and aligns as a whole, as today.

- A row of a long line reads one character for each cell from its horizontal place. A combining mark takes no cell, so many marks can end the row early.
- A long line shows no colors and no diagnostic underline. Both count bytes from the line start, which the row does not read.
- The pages of a window hold each short line. Of a long line they hold its start, its visible columns, and its end, with one page on each side.
- A step over the clusters of a long line reads 32 characters beyond the clusters that it passes.
  A cluster longer than that can split. The Stream-Safe Text Format of Unicode (UAX #15) allows 31 characters.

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
  On macOS no such call exists for a part of a file, so the worker copies the bytes.
- Undo after the save: an older step can name bytes of the old file. kvim keeps that file open while such a step exists.
  The system frees its space when the last such step leaves the history or the buffer closes.
- A write in place (hard link, foreign owner) first writes the complete staged copy, then copies it over the target.
  This is the backup copy of [`files.md`](files.md#write-in-place). It needs the same free space.
  The old bytes are gone then, so the undo history of the buffer ends with that save.
- The worker asks the file system for its free space before the write, and refuses a save that cannot fit.
- A page of the old file that lands at the same place in a page of the new file keeps its summary.
  Only such pages go through `copy_file_range`. Each other byte passes through one page buffer.
- The worker compares the size and the time of the old file in front of the stream and behind it.
  A file that changed in between fails the save, and the target stays as it was.
- A buffer whose load did not end refuses its save, because it holds only a part of its file.
- Each text state names the bytes of one file. An undo across a save reads the file in front of it.
  The buffer closes a file when no state of the history names it any longer.
- The undo file of a large file names its content by the hash of the page checksums, so no side reads the file for it.
  A write in place removes the undo file, because it ends the history.
- Behind an undo across a save the text reads an older file than its recovery baseline.
  The buffer then keeps no recovery record until the next save.
- A buffer that changed behind a released save keeps its pieces of the old file and stays modified.
  Behind a write in place these bytes are gone, so that buffer becomes read-only.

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
A page that does not read starts the check of the file, which names the row of the table.
The check reads no text: it compares the path with the open file, and a growth reads the old last page.

- A growth starts the index pass again at the old last page. The winbar shows its percent.
- A shorter file makes a clean buffer read-only too, because its index names bytes that are gone.
  `:e!` reads the file again.
- A buffer that reads an older file, as behind an undo across a save, is only compared with the path.
- An edit at the end of a file without a final line ending keeps the line ending that the load added.
  A growth cannot continue that text, so the buffer gets the mark `[!]` and stays editable.
- Follow jumps to a new line that is not resident as the count and `G` do, on a worker.
  Only the focused window runs such a command.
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

- The rule reads the present size of the buffer (D-046). A large file whose load runs counts as above `T`.
- `whole_text_service` of `kvim-language` decides for the server, the formatter, the commit marks, and the merge.
  A refusal is the typed value `LargeTextRefusal`.
- A buffer that grows above `T` closes its server document and drops its findings. One message names the services that end.
- A buffer that shrinks to `T` starts its servers and opens the document again. One message says so.
- A question to the server of such a buffer shows the refusal. A save skips the formatter and writes the text.
- A buffer above `T` with unsaved lines gets no merge. kvim marks the outside change and asks at `:w` (D-009).
- The loop builds no complete text. A server open, a replacement, and a formatter run carry a `DocumentText` snapshot.
  The language session or the process service builds the text on a blocking thread.
- A large buffer within `T` reads its pages for that build on the worker. The close of the buffer stops the reads.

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

So the pair scan, the text object scan, the whole-text search pass, and each counted motion leave the loop.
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
| The stored page index | `kvim-workspace` | A file in the state directory, with mode 0600 (D-046). |
| Settings | `kvim-settings` | See Settings. |
| Facade | `kvim-embed` | See The Facade. |

### The Path Of One Large Open

1. The file lane opens the file, reads its identity and its first page, and returns both.
2. The loop publishes the buffer with the paged storage and an index of one page.
3. An index job reads the file in order. It reports each batch of pages with the buffer identity and generation.
4. The loop appends each batch to the index. The buffer grows at its end, and no existing position moves.
5. A window that moves asks the page service for its pages. The loop pins them when they arrive.
6. The end of the file ends the job. A growth of the file later starts it again at the old end.
7. The worker writes the complete index to the state directory. The next open of the unchanged file reads it and no page.
   The file identity and the checksum of the last page validate it.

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

Both state files store changes only, for both storages.

- **Recovery record.** It holds the baseline, the path, and an appended log of transactions.
  The baseline of a whole file is its length and hash, as today. The baseline of a large file is its identity and the checksum of its first page.
  The open reads only that page, and the replay checks each replaced text.
  Each checkpoint appends the new transactions and synchronizes. A save or a clean buffer removes the record.
  The record of a whole file starts with the text of its first checkpoint, so a restart replays the log without the file.
  A file whose baseline differs gets the present recovery question, and Restore works for each status (D-012).
  Each change carries its replaced text. A large file replays its log over the file and merges over a changed file, as follow mode does.
  A change whose replaced text does not match becomes a conflict range with the user's lines. A large file whose file is gone refuses Restore (D-046).
- **The change store of a large file is that log.** The added text exists once: in the record and in its cache in memory.
- **Undo file.** It holds the hash of the saved text and a chain of changes, each with its removed and its inserted text.
  It holds no base text. Undo walks the chain backward from the saved text. Each change carries a checksum.
- The undo file keeps the newest steps whose texts sum to `T` bytes at most. The step count follows `UNDO_HISTORY_ENTRIES_MAX`.
- A step of a large file that removed more than that stays in memory for the session only.

### Lists And Floats

These rules end the fixed sizes of lists, of process output, and of the language float.

- **Streamed process output.** A process request can return its output in parts. The reader stops reading while the consumer holds enough.
  The pipe then stops the process. So a search and the Git status read have no output bound.
- **Lists that load rows.** A picker keeps the rows that the user reached and one screen more. A scroll to the end asks for the next part.
  A file walk sends every path to the matcher on its worker, and the list shows the best rows.
  So no picker has a candidate bound.
- **A float that scrolls.** The language float keeps the complete answer and scrolls. Only the nesting depth of the markup keeps a value.

### Settings

| Setting | Default | Meaning |
|---|---|---|
| `files.large_file_bytes` | `T` | A file above it opens as a large file. It replaces `files.max_file_bytes`. |
| `files.large_file_colors` | on | Color a large file with `syntect`. |
| `files.recovery_enabled`, `files.undo_file` | as today | They also cover large files. `files.recovery_max_bytes` ends. |

Every setting lives in `EditorSettings`. The page size and the cache size are constants with anchors, not settings.

### The Facade

- `settings.files.max_file_bytes` and the error `TooLarge` end. A host that set the value sets `large_file_bytes` instead.
- `WorktreeEditor::buffer_text_state` reports the active buffer: `BufferStorage`, its bytes and lines, and `WholeTextServices`.
  `BufferStorage::Large` carries `BufferLoad` with the read bytes and the total, and the read-only state.
  `save_percent` reports the written part of a streamed save.
- A host reads text with `request_buffer_text` and takes the `BufferText` with `take_buffer_text`.
  A whole buffer answers at once, and a large buffer answers from a worker through `dispatch` and `apply`.
  The text is the one of the request. A newer request makes the older one obsolete.
  `MemoryEditor::text` stays, because a memory editor is always a rope.
- `BufferTextRange::Whole` of a buffer above `T` returns `BufferTextRefusal::Large`, and `Loading` while the load runs.
  A line range above `T` bytes ends as `BufferTextOutcome::TooLong`, which is the bound of one text in memory.
- `report_source_change` works for a large file. Line ranges of the host are ignored there, and the growth rule decides.
  A replaced large file opens again, and the result is `SourceChangeResult::Reloaded`.
- The memory editor reads the visible columns of a line above `LONG_LINE_CHARS`, as the renderer does.
- `kvim_workspace::OpenError::TooLarge` ends. A whole read of a file above `T` returns `LoadRefusal::Large`, and the open uses the paged storage.
  A whole buffer whose file grew above `T` opens it again when it is clean, and reports a conflict otherwise.
- The change follows the stability policy of `docs/architecture.md`, with a migration note.

## Limits And Anchors (D-022)

| Value | Bound | Anchor |
|---|---|---|
| Threshold `T` | 20 MiB | The large-file threshold of VS Code (D-046). |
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
| Long line | above 65,535 characters | The same anchor. A row reads only its visible part. |
| Characters of one cluster in a long line | 32 | The Stream-Safe Text Format of Unicode (UAX #15): a base and 30 marks. |
| Jobs of one buffer | one running and one waiting of each kind | Structure. |
| Open descriptors | none | The system refuses, and kvim shows the cause. |
| Rows of a list, bytes of a float, output of a process | none | Structure: what the user reached; the pipe stops the process. |

## The Color Engine Crate

`syntect` 5.3.0 is the line engine (D-046). Its features are `parsing`, `default-syntaxes`, and `regex-fancy`.
So it runs pure Rust and loads no theme. Its speed is 0.2 to 3 MiB each second, so kvim colors visible lines only.

- `syntect` needs `bincode` 1.3.3, which has the advisory RUSTSEC-2025-0141. `deny.toml` names one exception for it.
  The exception ends with the first `syntect` release without `bincode`. The crate only decodes data that kvim ships.
- The syntax files come from the Sublime Text packages. Their license text is permissive and is no SPDX license.
  The dependency ledger of [`architecture.md`](architecture.md#dependency-ledger) records that text with the crate.
- These languages have a Tree-sitter grammar and no `syntect` syntax: assembly, fish, GLSL, Nix, SCSS, Terraform, TOML, TSX, TypeScript, and Zig.
  A large file of such a language shows plain text.

## What Stays Limited

- A large file has no language server, no formatter, no commit marks, no merge, and no Tree-sitter features. Each needs the whole text.
- Colors after a jump into the middle of a large file can be wrong until a construct ends.
- A regex match longer than one page inside a line above `T` bytes can be missed.
- A register takes at most `T` bytes. A larger delete works and fills no register.
- A save of a large file needs free space of the file size, also for one changed byte.
- Before the index reaches a line, a jump to it waits. A slow disk makes this wait long for a file of hundreds of GiB.
- A file that is not UTF-8 opens only up to its first invalid byte, and read-only.
- A file that another program rewrites in place under unsaved changes becomes read-only. kvim cannot rebuild its old bytes.

## Known Weak Points

- **The read interface.** Each text read becomes fallible. This touches most of `kvim-editor` and parts of `kvim-tui`. It is mechanical but wide.
- **Running a command twice.** A command runs on the loop and then again on a worker. Both runs must be pure. A hidden side effect would apply twice.
- **Two storages.** Each buffer feature needs a test for both. The seeded random test of the storages is the main guard.
- **The index pass on a slow disk.** A network drive can need hours for 100 GiB. The file stays usable from its start, and `Ctrl-C` stops the load.
- **Checksums cost time.** The pass hashes each byte. `xxhash-rust` is in the lock file through `notify`; a direct use needs the D-011 review.
- **Disk space after a save.** The old file stays open for undo and holds its space. A user sees less free space than expected.
- **Growth detection.** A program that rewrites the tail and then appends looks like growth until a page fails its checksum.
- **`syntect`.** The advisory, the speed, the missing syntaxes, and the wrong colors after a jump (see The Color Engine Crate).
- **Large changes in the state files.** A change that removes or restores most of a large file carries that text.
  The recovery record then holds it, and a checkpoint and a restore hold it in memory once.
- **A merge by position.** A restore over a changed large file checks each change at its own position.
  A file that gained lines above a change turns that change into a conflict.
- **The public interface.** `max_file_bytes` and `TooLarge` end. Maschine is the known host.

## Platform Notes

- **Linux.** `pread`, `copy_file_range`, and `statvfs` exist. An unlinked open file keeps its data. inotify reports each append of a log.
- **macOS.** `pread` and `statvfs` exist. No call copies a part of a file without the data, so a save copies bytes.
  FSEvents reports a growing file late and in groups; the incoming lines then arrive in larger steps.
  The memory page is 16 KiB on Apple silicon. The 64 KiB page of kvim is a multiple of it.
- **Both.** No memory map is used. A positioned read needs no shared file position, so workers read one descriptor in parallel.
