# Text Model

## Ownership

The `core` module owns the text model: coordinates, edit transactions, undo, and
redo. It performs no input or output. Its `BufferBytesMax` value owns the
persistent byte-limit invariant. Settings convert their configured primitive
into this value at composition boundaries.

The `editor` module builds transactions from motions and operators. The `tui`
module renders text and measures terminal cells. Neither module changes text
outside a transaction.

## Text Storage

A file above the threshold gets a paged storage, which [`large-files.md`](large-files.md#the-text-model) owns (D-046).

kvim stores buffer text in a `ropey` 1.6 rope. The rope converts between byte
offsets, character positions, and line indexes natively, so the five coordinate
types below convert without a local index. It keeps insertion and deletion cost
away from the buffer length, so one keystroke stays cheap in a large file.

The `core` module is the only module that uses the rope. It keeps the rope
private. Other modules receive validated coordinates and owned line text. The
[`architecture.md`](architecture.md) dependency ledger records the version
reason, the cost, and the later move to the 2.0 line.

## Coordinates

kvim keeps five text positions as distinct types or validated boundaries:

- Byte offset: a position in the UTF-8 byte sequence of the buffer.
- Character position: a count of Unicode scalar values.
- Line index: a zero-based line number in the buffer.
- Source column: a position inside one line, measured in the source text.
- Terminal-cell column: a position on the rendered screen row.

These five values differ for the same visible position. A multi-byte character
makes the byte offset larger than the character position. A wide character makes
the terminal-cell column larger than the source column. A tab expands to several
cells but occupies one source position.

Conflating these values corrupts text or cursor placement. A byte offset used as
a character position can split a UTF-8 sequence and produce invalid text. A
terminal-cell column used as a source column can place the cursor inside a
character or past the end of a line.

Each coordinate type validates its own invariant when it is constructed. A byte
offset must fall on a UTF-8 character boundary. A line index must exist in the
buffer. A source column must exist in its line. Conversion between coordinate
types is an explicit operation, never an implicit cast.

`core` defines the terminal-cell column type, but `core` does not measure cell
width. The terminal boundary measures width with `unicode-width` and constructs
the validated value. See [`architecture.md`](architecture.md) for that rule.

A language server measures a column in its own position encoding, which counts
UTF-8 bytes or UTF-16 code units. That column is a protocol value, not a
text-model coordinate. The language-server session converts every protocol
column into a source column at its own boundary, so no protocol column reaches
`core`. See [`language-services.md`](language-services.md).

## Edit Transactions

An edit transaction is the only way text changes. A transaction contains the
complete set of insertions, deletions, and replacements for one user-visible
change. Typing, paste, comment toggling, indent changes, and formatter edits all
apply as transactions.

A transaction is deterministic. Equal buffer content and equal transaction input
produce equal buffer content and equal cursor result.

Build a transaction against the current buffer generation and version. Validate
every range and the resulting byte length before any text changes. Apply the
complete transaction as one state change. A rejected transaction leaves text,
generation, version, dirty state, and history unchanged.

Each successful transaction increases the `BufferVersion` inside the current
`BufferRevision`. The revision combines a monotonic `BufferGeneration` with that
edit version. A full reload or replacement retains `BufferId`, increases the
generation, and starts a new version sequence at zero. `TextBuffer` derives the
next generation from the live buffer and accepts only a newly loaded replacement
with the same `BufferBytesMax`. This prevents callers from installing a revision
from another buffer. Every text-derived background request carries `BufferId`
and the complete revision. A publication gate rejects a result that differs in
either value. See [`responsiveness.md`](responsiveness.md) for the publication
check.

Each transaction, undo, and redo records the whole lines that it removed and
inserted as `LineSplice` values. A loaded or replaced text holds none. The
editor uses them to move the positions of other windows. See
[`windows.md`](windows.md).

Each transaction, undo, and redo also records the character ranges that it
replaced as `TextSplice` values. One value names the range of the text before
the change and the range of the text after it. A loaded text, a replaced text,
and a snapshot hold none.

The history names each text state with a `HistoryState`. A transaction produces
a state with a greater value. An undo and a redo return to a state with the
value that it had before. `TextBuffer::history_move` gives four states. They are
the state that the last change left and the state that it reached. They also
include the state below its undo step and the state below the oldest step. A
caller that keeps data for each undo step uses these values to find the data
again. It also uses them to drop the data of a step that left the history. The
findings of a language server use both records. See
[`language-services.md`](language-services.md).

## Undo And Redo

Undo and redo operate on undo steps, not on individual keystrokes. A step holds
one transaction, or every transaction of one Insert session part, which
[`input-actions.md`](input-actions.md#the-insert-session) defines. One undo
reverses one step. One redo reapplies one reversed step.

The history composes the transactions of one step into one change. The removed
text is therefore at most the text in front of the step. The inserted text is at
most the text behind it. So the buffer byte limit bounds an open step without a
further limit.

A step records the cursor position where it started. Undo restores that
position. A step of one transaction also records the position behind it, which
redo restores. Redo of an Insert step restores the start position.

A new step after an undo discards the redo entries above the current position.

Undo history is bounded twice. One buffer keeps at most 1000 applied
steps, which matches the reference Neovim `undolevels` value. One buffer
also keeps at most 16 MiB of replaced and inserted text, which is four times the
maximum file size. The buffer drops the oldest entries until both bounds hold.
The bounds belong to `core`, not to `EditorSettings`, because they protect the
text model against unbounded memory instead of adjusting editor behavior.

A buffer is dirty while its history position differs from the position of the
last save. Undo back to that position makes the buffer clean again. A buffer
whose saved position falls out of the bounded history stays dirty until the next
save.

Dot-repeat replays the description of the last change, not the recorded result. The `editor` module owns that description.

[`files.md`](files.md) owns persistent undo files.

## UTF-8 And Line Endings

kvim loads regular UTF-8 files. It rejects other encodings with a typed result
and a clear message. It does not guess an encoding and it does not transcode.

Every buffer operation preserves UTF-8 boundaries. A transaction that would
split a character is invalid. A byte offset that falls inside a character is a
typed error, never a panic. Every transaction range uses character positions, so
an applied transaction cannot split a character.

A combining mark keeps its own character position. `core` validates character
boundaries only, because a grapheme cluster boundary needs a segmentation table
that `core` does not hold. The `editor` module owns that table.

Every cursor column stands on a grapheme cluster boundary of its line. The
`Cursor` constructors hold the rule. Every motion, every clamp, and every
operator range reaches one of them. So no cursor stands between a letter and its
combining mark. One horizontal step passes one whole cluster, and one backward
delete removes one whole cluster.

A range keeps the same rule. One module of `editor` turns cursor positions into
character ranges. So an inclusive end, a Visual selection, a rectangle, and a
paste position never stop inside a cluster. A rectangle names character columns,
so it widens to whole clusters on each line. The word motions and the word
objects give a cluster the class of its first character.

The rule bounds its own cost. `core` reports whether one line holds ASCII
characters only, and an ASCII line needs no segmentation, because every ASCII
character is its own cluster. A line that holds other characters is segmented,
and the file settings bound one buffer, so they bound that work.

Only a line feed (LF) and a carriage return with a line feed (CRLF) end a line.
Every other character is text inside its line. That includes a lone carriage
return, a vertical tab, a form feed, U+0085, U+2028, and U+2029. A line ending is
a terminator, not text of its line. `core` owns this definition.

`ropey` can end lines at more characters. The workspace disables that feature,
so `TextBuffer` counts the same lines. A `ropey` feature applies to a complete
build. A host that enables `cr_lines` or `unicode_lines` therefore breaks the
definition, and `core` asserts when it creates the first buffer.

Each line keeps its own ending, so one file can hold LF and CRLF lines. An edit
that moves a line moves its ending with it. kvim uses the ending of the first
line for new lines. Text that is new to the buffer takes that ending for each of
its lines. Such text is typed text, pasted text, and the edit of a formatter or
of a language server.

A register holds lines that end with LF alone, whatever buffer it came from. The
clipboard receives that form. A paste gives the lines the ending of its buffer.

An external formatter answers with a complete document. kvim gives that document
CRLF endings when every line of the buffer ends with CRLF. Otherwise kvim takes
the document as the formatter wrote it.

## Lines And The File End

A line ending terminates its line. It does not separate that line from an empty
line behind it. A file that ends with one line ending therefore holds as many
lines as it holds line endings. This is the count that the reference editor
shows. `"one\ntwo\n"` and `"one\ntwo"` both hold two lines.

The buffer text always ends with a line ending. The last line then carries a
terminator like every other line, so `o`, `Enter`, and a paste open a new line
behind it. `core` terminates the last line when the loaded text ends without one.

A save writes the buffer text. Text that is not empty therefore always ends with
a line ending, also for a new file and for a file that had none. The load does
not mark such a buffer as modified.

A buffer can hold no line, as in the reference editor. That is the state of a
new file, of an empty file, and of a buffer after a linewise delete of every
line. It is also the state when that delete removes only one empty line. It
shows one empty line, and its save writes no byte. A buffer with one empty line
writes one line ending. An insert gives the buffer a line, and undo restores the
earlier state. `files.md` owns the save.

A buffer always shows at least one line, so a delete of every line keeps one
line ending in the buffer text. Every planned edit keeps the terminator of the
last line.

## Size Limits

[`large-files.md`](large-files.md) owns the target (D-046): a threshold of 20 MiB and a paged storage above it.
The 4 MiB bound below is temporary and holds until the code has that storage.

`TextBuffer` owns a validated byte limit. The limit is a persistent buffer
invariant, not broad editor configuration. Construction, transactions, undo,
redo, reload transfer, and snapshots preserve it. A staged change above the
limit returns a typed error before it changes text, generation, version, dirty
state, or history.

The limit applies to logical file-content bytes, which are the bytes that a
save writes. A last line ending that the load added counts. A file that would
pass the limit after a save is therefore refused at load, so kvim can open every
file that it saved. A buffer that holds no line counts zero bytes.

Each transaction calculates the exact resulting logical UTF-8 byte size from
the current logical size, removed ranges, and replacement strings. It uses
checked arithmetic and does not allocate a duplicate buffer for this check.
Undo and redo can only restore previously valid states and assert that those
states remain within the persistent limit.

kvim rejects an oversized file before it publishes a buffer. Rejection happens
before parsing, highlighting, or rendering. `EditorSettings` supplies the
initial configured limit at the public construction boundary.

The default maximum file size is 4 MiB. ReviewGraph uses the same bound for
analysis sources. The rope holds a 4 MiB buffer without trouble, so the bound
stays at 4 MiB. `core` rejects a larger text with a typed error before it builds
a buffer.

## Indent Policy

The default indent policy uses soft tabs. kvim inserts spaces for the tab key.
The tab width is four, and it measures how wide one existing tab character
draws.

One indent level is a separate width. `EditorSettings` resolves it against the
language of the buffer, so a Nix buffer steps by two columns and a Rust buffer
steps by four. See [`settings.md`](settings.md) for the resolution order.

The tab key inserts one indent level, and the Visual `<` and `>` commands change
the selection by one indent level. The comment toggle preserves the existing
indent of each affected line.

`kvim-core` supplies the indent measurement, the indent rendering, and the shift
step through `IndentPolicy`. It accepts only resolved tab and shift values.
`kvim-editor` resolves `EditorSettings` and the language width into that policy,
and owns the automatic indent rule and the shift commands.

## Automatic Indent

A new line receives an automatic indent. The `Enter` key in Insert mode and the
`o` and `O` commands all use the same rule.

The language adapter owns the rule. The syntax-tree rule derives the indent from
the parse result. A new line inside a block gains one level. A closing delimiter
loses one level. The adapter names the node kinds and the delimiters of its
language, so the rule holds for every language. See
[`language-services.md`](language-services.md).

kvim uses a fallback rule when no adapter serves the buffer, or when the syntax
tree for the current buffer version is not yet available. The fallback copies the
indent of the previous non-empty line. The fallback never blocks the terminal
event loop while it waits for a parse result.

A Visual selection move uses the same rule. The moved block takes the automatic
indent of a new line at the end of the line that it lands behind. A block that
moves into a scope gains one level, and a block that leaves a scope loses one
level. The block keeps its internal relative indent, and an empty line inside
the block stays empty.

The automatic indent is part of the same edit transaction as the new line, or as
the moved block. One undo reverses both.

The language adapter declares the width of one indent level for its language,
exactly as it already declares its comment token and its indent scopes.
`EditorSettings` keeps an override that wins for every language, and keeps the
fallback width for a buffer that no adapter serves. See
[`settings.md`](settings.md) for the resolution order.

## Backward Delete

The `Backspace` key in Insert mode deletes the character before the cursor. At
column zero it removes the complete line ending before the cursor line, so the
two lines join. At the start of the buffer it changes nothing.

The delete is one edit transaction, so one undo reverses it. The delete writes
no register.
